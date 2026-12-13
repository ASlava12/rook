//! Every editor owns its own ACP peer, runtime pool and cancellation scope.
//! They share the daemon's store, admission lock and shutdown accounting.
use crate::AppState;
use anyhow::Result;
use rook_acp::bridge::Endpoint;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::TcpStream,
    task::JoinSet,
};

#[derive(Default)]
pub(crate) struct Reservations(Mutex<HashSet<u128>>);
impl Reservations {
    pub fn contains(&self, id: u128) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).contains(&id)
    }
}
struct Host(Arc<AppState>, Arc<rook_acp::JobPool>);
struct Guard {
    run: crate::Running,
    id: u128,
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.run.0.work.1.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
    }
}
#[async_trait::async_trait]
impl rook_acp::Admission for Host {
    fn job_pool(&self) -> Option<&rook_acp::JobPool> {
        Some(&self.1)
    }
    async fn reserve(&self, id: u128) -> Result<Box<dyn Send>, String> {
        let state = &self.0;
        let _admission = state.work.0.lock().await;
        if state.drain.active() {
            return Err("daemon is draining".into());
        }
        if state.live.read().await.get(&id).is_some_and(|l| l.running()) || state.work.1.contains(id) {
            return Err("this session already has an active turn".into());
        }
        if rook_core::work::managed::for_session(&*state.rook.read().await, id)
            .map_err(|e| e.to_string())?
            .is_some_and(|run| run.status.runnable())
        {
            return Err("this session belongs to an active goal".into());
        }
        state.work.1.0.lock().unwrap_or_else(|e| e.into_inner()).insert(id);
        Ok(Box::new(Guard { run: state.turn_started(), id }))
    }
}

pub struct Server {
    jobs: Arc<rook_acp::JobPool>,
    state: Arc<AppState>,
    endpoint: Endpoint,
    listener: tokio::task::JoinHandle<()>,
}
impl Server {
    pub async fn stop(self) {
        self.endpoint.unpublish();
        self.listener.abort();
        let _ = self.listener.await;
        self.jobs.reap(&*self.state.rook.read().await);
    }
}
pub async fn start(state: Arc<AppState>) -> Result<Server> {
    let max = state.rook.read().await.config.server.max_acp_sessions;
    let (endpoint, socket) = Endpoint::bind().await?;
    let auth = endpoint.clone();
    let jobs = Arc::new(rook_acp::JobPool::default());
    let server_jobs = jobs.clone();
    let server_state = state.clone();
    let listener = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                _=tick.tick()=>jobs.reap(&*state.rook.read().await),
                Some(_)=clients.join_next(), if !clients.is_empty()=>{},
                result=socket.accept()=>{
                    let Ok((stream,_))=result else{tokio::time::sleep(Duration::from_millis(100)).await;continue;};
                    if clients.len()>=max{continue;}
                    clients.spawn(serve(state.clone(),auth.clone(),stream,jobs.clone()));
                }
            }
        }
    });
    Ok(Server { endpoint, listener, jobs: server_jobs, state: server_state })
}
async fn serve(
    state: Arc<AppState>,
    endpoint: Endpoint,
    mut stream: TcpStream,
    jobs: Arc<rook_acp::JobPool>,
) -> Result<()> {
    stream.set_nodelay(true)?;
    let target = tokio::time::timeout(Duration::from_secs(5), endpoint.authenticate(&mut stream)).await??;
    let seed = state.rook.read().await.workspace_seed();
    let engine = match tokio::task::spawn_blocking(move || target.open(seed)).await? {
        Ok(engine) => engine,
        Err(error) => {
            let reason = error.to_string();
            let bytes = reason.as_bytes();
            let n = bytes.len().min(4096);
            stream.write_u16(n as u16).await?;
            stream.write_all(&bytes[..n]).await?;
            return Ok(());
        }
    };
    stream.write_u16(0).await?;
    let (read, write) = stream.into_split();
    rook_acp::serve_with_admission(engine, BufReader::new(read), write, Some(Arc::new(Host(state, jobs))))
        .await?;
    Ok(())
}
