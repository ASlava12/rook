//! Private local transport for concurrent editor connections. A fresh key is
//! published only in the user's Rook home. Both peers prove possession before
//! the client forwards any editor traffic. Independent of the public HTTP API.
use anyhow::{Context, Result, ensure};
use hmac::{Hmac, Mac};
use rook_core::{Config, Rook, service::WorkspaceSeed};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{io::Write, net::Ipv4Addr, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

#[derive(Serialize, Deserialize)]
pub struct Target {
    pub cwd: PathBuf,
    pub profile: Option<(String, String)>,
    pub local: bool,
}
impl Target {
    pub fn open(self, seed: WorkspaceSeed) -> Result<Rook> {
        if let Some((name, id)) = self.profile {
            ensure!(!self.local, "conflicting ACP workspace options");
            return super::ssh_project::open(name, id, Some(seed));
        }
        ensure!(self.cwd.is_absolute() && self.cwd.is_dir(), "invalid editor workspace");
        let rook = project(self.cwd.canonicalize()?, Some(seed))?;
        ensure!(
            !self.local || !rook.config.execution_environment.native_workspace,
            "native SSH workspace configured; select an explicit SSH profile"
        );
        Ok(rook)
    }
}
pub(super) fn project(root: PathBuf, seed: Option<WorkspaceSeed>) -> Result<Rook> {
    match seed {
        None => Ok(Rook::open(Some(root))?),
        Some(seed) => {
            let config = Config::load_for(&root)?;
            let mut rook = seed.build(root);
            rook.config = config;
            Ok(rook)
        }
    }
}

fn path() -> PathBuf {
    rook_core::paths::home().join("rookd.acp-v1")
}
fn random() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("ACP randomness: {e}"))?;
    Ok(bytes)
}
#[derive(Serialize, Deserialize, Clone)]
pub struct Endpoint {
    port: u16,
    key: [u8; 32],
}
impl Endpoint {
    pub async fn bind() -> Result<(Self, TcpListener)> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let endpoint = Self { port: listener.local_addr()?.port(), key: random()? };
        let mut file = tempfile::NamedTempFile::new_in(rook_core::paths::home())?;
        file.write_all(&serde_json::to_vec(&endpoint)?)?;
        file.persist(path())?;
        Ok((endpoint, listener))
    }
    pub fn unpublish(&self) {
        if Self::read().is_ok_and(|e| e.key == self.key) {
            let _ = std::fs::remove_file(path());
        }
    }
    fn read() -> Result<Self> {
        let file =
            std::fs::File::open(path()).context("shared ACP unavailable; update rookd and restart it")?;
        ensure!(file.metadata()?.len() < 2048, "invalid ACP endpoint");
        Ok(serde_json::from_reader(file)?)
    }
    fn proof(&self, role: u8, client: &[u8; 32], server: &[u8; 32], data: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC accepts a 32-byte key");
        mac.update(&[role]);
        mac.update(client);
        mac.update(server);
        mac.update(data);
        mac
    }
    pub async fn authenticate(&self, s: &mut TcpStream) -> Result<Target> {
        let mut client = [0; 32];
        s.read_exact(&mut client).await?;
        let server = random()?;
        s.write_all(&server).await?;
        s.write_all(&self.proof(1, &client, &server, &[]).finalize().into_bytes()).await?;
        let n = s.read_u32().await? as usize;
        ensure!(n <= 16384, "oversized ACP target");
        let mut data = vec![0; n];
        s.read_exact(&mut data).await?;
        let mut proof = [0; 32];
        s.read_exact(&mut proof).await?;
        self.proof(2, &client, &server, &data)
            .verify_slice(&proof)
            .map_err(|_| anyhow::anyhow!("invalid ACP client"))?;
        Ok(serde_json::from_slice(&data)?)
    }
    async fn connect(&self, target: &Target) -> Result<TcpStream> {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).await?;
        s.set_nodelay(true)?;
        let client = random()?;
        s.write_all(&client).await?;
        let mut server = [0; 32];
        let mut proof = [0; 32];
        s.read_exact(&mut server).await?;
        s.read_exact(&mut proof).await?;
        self.proof(1, &client, &server, &[])
            .verify_slice(&proof)
            .map_err(|_| anyhow::anyhow!("invalid ACP server"))?;
        let data = serde_json::to_vec(target)?;
        ensure!(data.len() <= 16384, "oversized ACP target");
        s.write_u32(data.len() as u32).await?;
        s.write_all(&data).await?;
        s.write_all(&self.proof(2, &client, &server, &data).finalize().into_bytes()).await?;
        let size = s.read_u16().await? as usize;
        if size != 0 {
            let mut error = vec![0; size];
            s.read_exact(&mut error).await?;
            anyhow::bail!("{}", String::from_utf8_lossy(&error));
        }
        Ok(s)
    }
}
pub async fn relay(target: Target) -> Result<()> {
    let endpoint = Endpoint::read()?;
    let s = tokio::time::timeout(Duration::from_secs(30), endpoint.connect(&target)).await??;
    let (mut reader, mut writer) = s.into_split();
    let mut input = tokio::io::stdin();
    let mut output = tokio::io::stdout();
    let upstream = async {
        tokio::io::copy(&mut input, &mut writer).await?;
        writer.shutdown().await
    };
    {
        let downstream = tokio::io::copy(&mut reader, &mut output);
        tokio::pin!(downstream);
        tokio::select! {
            result = upstream => {
                result?;
                downstream.await?;
            }
            result = &mut downstream => { result?; }
        }
    }
    output.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stale_key_never_admits_an_editor() {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let server = Endpoint { key: [1; 32], port: socket.local_addr().unwrap().port() };
        let client = Endpoint { key: [2; 32], port: server.port };
        let target = Target { cwd: "/example".into(), profile: None, local: true };
        let (accepted, connected) = tokio::join!(
            async {
                let (mut stream, _) = socket.accept().await.unwrap();
                server.authenticate(&mut stream).await
            },
            client.connect(&target)
        );
        assert!(accepted.is_err() && connected.is_err());
    }
}
