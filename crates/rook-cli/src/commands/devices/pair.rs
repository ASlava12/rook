//! Single-use interactive link. Never accept approval through stdin pipes or --yes.
use anyhow::{Context, Result, bail, ensure};
use crossterm::{
    cursor::MoveTo,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use rook_core::remote_agents::{channel::Identity, devices::Registry};
use sha2::{Digest, Sha256};
use std::{
    io::{self, IsTerminal, Read},
    net::SocketAddr,
    path::Path,
    time::{Duration, Instant},
};
use tokio::net::TcpListener;

struct Screen;
impl Screen {
    fn enter() -> Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(io::stderr(), EnterAlternateScreen, Clear(ClearType::All), MoveTo(0, 0))?;
        Ok(guard)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stderr(), Clear(ClearType::All), LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

fn key(wait: Duration) -> Result<Option<KeyCode>> {
    if event::poll(wait)?
        && let Event::Key(k) = event::read()?
        && k.kind == KeyEventKind::Press
    {
        match k.code {
            KeyCode::Esc => bail!("Pairing cancelled"),
            KeyCode::Char('c' | 'C') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                bail!("Pairing cancelled")
            }
            code => return Ok(Some(code)),
        }
    }
    Ok(None)
}

fn approve(route: &str, fingerprint: &str, deadline: Instant, tasks: bool) -> Result<()> {
    execute!(io::stderr(), Clear(ClearType::All), MoveTo(0, 0))?;
    let access = if tasks { "enabled" } else { "disabled" };
    eprint!(
        "Grant access to route {route} with tasks {access}?\r\nPhone SHA-256  {fingerprint}\r\nCompare the entire fingerprint with your device.\r\nEnter its last 8 hex digits and press Enter, or Esc to cancel.\r\n"
    );
    let mut input = String::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        ensure!(!left.is_zero(), "Pairing expired");
        eprint!("\r> {input:<8}");
        match key(left)? {
            Some(KeyCode::Enter) => {
                ensure!(
                    input.eq_ignore_ascii_case(&fingerprint[56..]),
                    "Fingerprint mismatch, pairing cancelled"
                );
                return Ok(());
            }
            Some(KeyCode::Backspace) => {
                input.pop();
            }
            Some(KeyCode::Char(c)) if c.is_ascii_hexdigit() && input.len() < 8 => input.push(c),
            _ => {}
        }
    }
}

fn certificate(path: &Path) -> Result<Vec<u8>> {
    ensure!(path.symlink_metadata()?.is_file(), "Expected a regular DER file");
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(4097).read_to_end(&mut bytes)?;
    ensure!((1..=4096).contains(&bytes.len()), "Expected 1 to 4096 bytes of DER");
    Ok(bytes)
}

pub(super) fn run(
    registry: &Registry,
    route: &str,
    bind: SocketAddr,
    path: &Path,
    json: bool,
    tasks: bool,
) -> Result<()> {
    let ip = bind.ip().to_canonical();
    ensure!(!ip.is_unspecified() && !ip.is_multicast(), "Select a specific local interface IP");
    ensure!(
        !json && io::stdin().is_terminal() && io::stderr().is_terminal() && io::stdout().is_terminal(),
        "Pairing requires an interactive terminal without --json or redirection"
    );
    let der = certificate(path).with_context(|| format!("Cannot read --phone-cert {}", path.display()))?;
    let host = Identity::operator().context("Read host identity (first run rook devices identity --init)")?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let listener = TcpListener::bind(bind).await.context("Cannot open pairing port")?;
        let deadline = Instant::now()+Duration::from_secs(300);
        let (offer, invitation) = host.invite(registry, route).context("Cannot invite controller for this route")?;
        let screen = Screen::enter()?;
        eprint!("Pair once for {route} at {} within 5 minutes. Esc cancels.\r\nKeep this invitation private.\r\n{}\r\n",listener.local_addr()?, invitation.expose());
        let receive = async {
            let (socket, _) = listener.accept().await?;
            drop(listener);
            offer.receive(socket, &der).await
        };
        tokio::pin!(receive);
        let pending = loop {
            tokio::select! {
                result = &mut receive => break result.context("Controller handshake failed")?,
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    ensure!(Instant::now()<deadline,"Pairing expired");
                    key(Duration::ZERO)?;
                }
            }
        };
        drop(invitation);
        // Discard input queued while the invitation was visible.
        while event::poll(Duration::ZERO)? {
            ensure!(Instant::now() < deadline, "Pairing expired");
            key(Duration::ZERO)?;
        }
        approve(route, &hex::encode(Sha256::digest(&der)), deadline, tasks)?;
        drop(screen);
        let (device, receipt) = pending.confirm_with_tasks(tasks).context("Cannot confirm controller")?;
        let confirmed = receipt.send_confirmed().await.with_context(|| format!("Registration persisted but receipt delivery failed. Revoke with rook devices revoke {}",device.id))?;
        println!("Registered controller {} on {route}.", device.id);
        if !confirmed {
            println!("Legacy phone protocol. Check that the computer appears on the phone before relying on this registration.");
        }
        Ok(())
    })
}
