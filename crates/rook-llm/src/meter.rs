//! Per-operation HTTP observations. Never retain prompts, bodies or headers.
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::{sync::watch, time::Instant};

#[derive(Clone, Copy)]
pub struct Observation {
    pub failure: Option<&'static str>,
    pub phase: &'static str,
    pub since: Instant,
    pub bytes: u64,
    pub reasoning: Option<u64>,
    pub cached: Option<u64>,
}

pub struct Meter {
    bytes: Arc<AtomicU64>,
    state: watch::Sender<Observation>,
    connect: Option<u32>,
}

tokio::task_local! { static ACTIVE: Arc<Meter>; }

impl Meter {
    pub fn new(connect: Option<u32>) -> Arc<Self> {
        Arc::new(Self {
            connect,
            bytes: Arc::default(),
            state: watch::channel(Observation {
                failure: None,
                phase: "pending",
                since: Instant::now(),
                bytes: 0,
                reasoning: None,
                cached: None,
            })
            .0,
        })
    }

    pub fn begin_attempt(&self) {
        self.state.send_modify(|s| {
            s.since = Instant::now();
            s.phase = "pending";
            s.failure = None;
        });
    }
    pub fn subscribe(&self) -> watch::Receiver<Observation> {
        self.state.subscribe()
    }
    pub fn snapshot(&self) -> Observation {
        *self.state.borrow()
    }
    pub async fn scope<F: std::future::Future>(self: &Arc<Self>, operation: F) -> F::Output {
        crate::with_response_meter(self.bytes.clone(), ACTIVE.scope(self.clone(), operation)).await
    }
}

pub(crate) fn active() -> bool {
    ACTIVE.try_with(|_| ()).is_ok()
}
pub(crate) fn connect_seconds() -> u32 {
    ACTIVE.try_with(|m| m.connect).ok().flatten().unwrap_or(15)
}
pub(crate) fn phase(name: &'static str) {
    let _ = ACTIVE.try_with(|m| {
        m.state.send_modify(|s| {
            if name == "headers" {
                s.failure = None;
            }
            s.phase = name;
            s.since = Instant::now();
            s.bytes = m.bytes.load(Ordering::Relaxed);
        })
    });
}
pub(crate) fn detail(reasoning: Option<u32>, cached: Option<u32>) {
    let _ = ACTIVE.try_with(|m| {
        m.state.send_modify(|s| {
            if let Some(n) = reasoning {
                *s.reasoning.get_or_insert(0) += u64::from(n);
            }
            if let Some(n) = cached {
                *s.cached.get_or_insert(0) += u64::from(n);
            }
        })
    });
}

// Classify before reqwest's error chain is reduced to a localized string.
pub(crate) fn failed(error: &reqwest::Error) {
    use std::io::ErrorKind;
    let _ = ACTIVE.try_with(|m| {
        let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error);
        let mut code = if error.is_timeout() {
            "timeout"
        } else if error.is_connect() {
            "connect"
        } else {
            "transport"
        };
        while let Some(err) = cause {
            if let Some(io) = err.downcast_ref::<std::io::Error>() {
                match io.kind() {
                    ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe => {
                        code = "connection_reset";
                        break;
                    }
                    ErrorKind::UnexpectedEof => {
                        code = "unexpected_eof";
                        break;
                    }
                    ErrorKind::ConnectionRefused => {
                        code = "connection_refused";
                        break;
                    }
                    ErrorKind::TimedOut => {
                        code = "timeout";
                        break;
                    }
                    _ => {}
                }
            }
            if err.to_string().contains("connection closed before message completed")
                || err.to_string().contains("end of file before message length reached")
            {
                code = "unexpected_eof";
            }
            cause = err.source();
        }
        m.state.send_modify(|s| s.failure = Some(code));
    });
}
