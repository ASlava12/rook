use crate::args::DeviceAction;
use anyhow::{Context, Result, bail, ensure};
use rook_contain::files::RecoveryFiles;
use rook_core::remote_agents::{
    channel::{
        Identity,
        enrollment::PairedHost,
        request::{ResultDownload, Submission, TaskView},
    },
    pairing::Invitation,
};
use std::{
    io::{self, IsTerminal, Read},
    net::SocketAddr,
    path::Path,
    time::Duration,
};
use tokio::{net::TcpStream, time::timeout};

fn invitation() -> Result<String> {
    use crossterm::{
        event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
        terminal,
    };
    let mut payload = String::new();
    if !io::stdin().is_terminal() {
        io::stdin().take(129).read_to_string(&mut payload)?;
        ensure!(payload.len() <= 128, "Invitation too long");
        payload.truncate(payload.trim_end().len());
        return Ok(payload);
    }
    struct Raw;
    impl Drop for Raw {
        fn drop(&mut self) {
            let _ = terminal::disable_raw_mode();
        }
    }
    eprintln!("Enter private invitation (hidden), then press Enter. Esc cancels.");
    terminal::enable_raw_mode()?;
    let _guard = Raw;
    loop {
        if let Event::Key(k) = event::read()? {
            if k.kind == KeyEventKind::Release {
                continue;
            }
            match k.code {
                KeyCode::Esc => bail!("Cancelled"),
                KeyCode::Char('c' | 'C') if k.modifiers.contains(KeyModifiers::CONTROL) => bail!("Cancelled"),
                KeyCode::Enter => return Ok(payload),
                KeyCode::Backspace => {
                    payload.pop();
                }
                KeyCode::Char(c) if c.is_ascii_graphic() => {
                    ensure!(payload.len() < 128, "Invitation too long");
                    payload.push(c);
                }
                _ => {}
            }
        }
    }
}

async fn socket(addr: SocketAddr) -> Result<TcpStream> {
    let ip = addr.ip().to_canonical();
    ensure!(
        !ip.is_unspecified() && !ip.is_multicast() && addr.port() != 0,
        "Expected a specific host IP and port"
    );
    Ok(timeout(Duration::from_secs(10), TcpStream::connect(addr))
        .await
        .context("Controller connection timed out")??)
}

fn runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()
}

pub(super) fn join(addr: SocketAddr, json: bool) -> Result<()> {
    let identity = Identity::operator().context("Run rook devices identity --init first")?;
    let dir = RecoveryFiles::open(&rook_core::paths::home(), Path::new("controllers"), false)?;
    let payload = invitation()?;
    let pin = Invitation::scan(&payload).map_err(anyhow::Error::msg)?;
    ensure!(pin != identity.pin(), "Use a separate controller identity");
    eprintln!("Compare controller SHA-256 {} on the host before approving.", hex::encode(identity.pin()));
    let paired = runtime()?
        .block_on(async { Ok::<_, anyhow::Error>(identity.pair(socket(addr).await?, &payload).await?) })
        .context("Pairing failed. Check host approval and registration before retrying")?;
    let handle = format!("{}.{}", hex::encode(pin), paired.id);
    let name = format!("host-{handle}.der");
    ensure!(
        dir.write_new(Path::new(&name), paired.certificate.as_ref())
            .with_context(|| format!("Cannot save host. Revoke registration {} on host", paired.id))?,
        "Host handle already exists"
    );
    if json {
        println!("{}", serde_json::json!({"host":handle}));
    } else {
        println!("{handle}");
    }
    Ok(())
}

#[derive(Debug, Default)]
struct DeliveryBackoff {
    consecutive: usize,
}

impl DeliveryBackoff {
    const SCHEDULE_SECS: [u64; 5] = [5, 10, 20, 40, 60];

    /// Delay for the *next* retry, advancing the consecutive-failure counter.
    fn next_delay(&mut self) -> Duration {
        let index = self.consecutive.min(Self::SCHEDULE_SECS.len() - 1);
        self.consecutive = self.consecutive.saturating_add(1);
        Duration::from_secs(Self::SCHEDULE_SECS[index])
    }

    fn reset(&mut self) {
        self.consecutive = 0;
    }
}

pub(super) fn publish(id: &str, address: SocketAddr, refresh: bool, json: bool) -> Result<()> {
    let identity = Identity::operator()?;
    runtime()?.block_on(async {
        let publish = async {
            let mut backoff = DeliveryBackoff::default();
            loop {
                let settings = rook_core::Config::load()?.remote_agents.discovery;
                let count = match identity.publish_registration(&settings, id, address).await {
                    Ok(count) => {
                        backoff.reset();
                        count
                    }
                    Err(error)
                        if refresh && rook_core::remote_agents::discovery::is_delivery_failure(&error) =>
                    {
                        let delay = backoff.next_delay();
                        eprintln!(
                            "Discovery publication failed ({error}). Retrying in {}s.",
                            delay.as_secs()
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    Err(error) => return Err(error).context("Discovery publication failed"),
                };
                if json {
                    println!("{}", serde_json::json!({"acknowledged":count}));
                } else {
                    println!("{count} discovery nodes acknowledged the encrypted address.");
                }
                if !refresh {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(120)).await;
            }
            Ok(())
        };
        tokio::select! {
            result=publish=>result,
            result=tokio::signal::ctrl_c(), if refresh=>Ok(result?),
        }
    })
}

pub(super) fn control(
    addr: Option<SocketAddr>,
    handle: &str,
    action: DeviceAction,
    json: bool,
) -> Result<()> {
    let (pin, id) = handle.split_once('.').context("Expected host handle from join")?;
    ensure!(
        pin.len() == 64 && id.len() == 32 && pin.bytes().chain(id.bytes()).all(|b| b.is_ascii_hexdigit()),
        "Invalid host handle"
    );
    let mut host = [0; 32];
    hex::decode_to_slice(pin, &mut host)?;
    let dir = RecoveryFiles::open(&rook_core::paths::home(), Path::new("controllers"), false)?;
    let der = dir.read(Path::new(&format!("host-{handle}.der")), 4096).context("Cannot load paired host")?;
    let paired = PairedHost { certificate: der.into(), id: id.to_owned() };
    let identity = Identity::operator()?;
    let task = if matches!(action, DeviceAction::Submit) {
        let mut text = String::new();
        io::stdin().take(16385).read_to_string(&mut text)?;
        ensure!(
            text.len() <= 16384 && !text.trim().is_empty(),
            "Expected 1 to 16384 bytes of task text on stdin"
        );
        Some(Submission::new(text, rook_core::work::managed::now())?)
    } else {
        None
    };
    runtime()?.block_on(async {
        if matches!(action, DeviceAction::Provision) {
            let direct = addr.context("Provision requires --connect")?;
            identity
                .provision_discovery(socket(direct).await?, &paired, host)
                .await
                .context("Cannot provision discovery. Publish on the host first")?;
            if json {
                println!("{}", serde_json::json!({"provisioned":true}));
            } else {
                println!("Discovery reader saved for this registration.");
            }
            return Ok(());
        }
        let addr = match addr {
            Some(addr) => addr,
            None => {
                let settings = rook_core::Config::load()?.remote_agents.discovery;
                identity.discover_registration(&settings, host, id).await.context(
                    "Cannot locate paired host. Check discovery settings and provision over --connect first",
                )?
            }
        };
        let connect = || async {
            Ok::<_, anyhow::Error>(
                identity
                    .connect_registered(socket(addr).await?, &paired, host)
                    .await
                    .context("Check controller address, pairing and route permissions")?,
            )
        };
        let mut channel = connect().await?;
        if let Some(task) = task {
            let accepted = match channel.submit(&task).await {
                Ok(a) => a,
                Err(_) => async { connect().await?.submit(&task).await.map_err(anyhow::Error::from) }
                    .await
                    .context("Delivery uncertain. Check the host before submitting again")?,
            };
            if json {
                println!("{}", serde_json::to_string(&accepted)?);
            } else {
                println!("{}", accepted.receipt);
            }
            return Ok(());
        }
        match action {
            DeviceAction::Submit | DeviceAction::Provision => unreachable!("handled before dispatch"),
            DeviceAction::Probe => {
                channel.probe().await.context("probe failed")?;
                if json {
                    println!("{}", serde_json::json!({ "probe": "ok" }));
                } else {
                    println!("probe ok");
                }
            }
            DeviceAction::Status { receipt } => {
                let view = channel.status(&receipt).await.context("status failed")?;
                print_view(&receipt, &view, json)?;
            }
            DeviceAction::Cancel { receipt } => {
                let view = channel.cancel(&receipt).await.context("cancel failed")?;
                print_view(&receipt, &view, json)?;
            }
            DeviceAction::Result { receipt } => {
                let mut download = ResultDownload::new(host, &receipt, RESULT_LIMIT)
                    .context("result download init failed")?;
                let mut retried = false;
                loop {
                    // A planned rotation must not spend the one transport retry.
                    if channel.remaining_commands() == 0 {
                        channel = connect().await?;
                    }
                    match download.advance(&mut channel).await {
                        Ok(true) => break,
                        Ok(false) => continue,
                        Err(error)
                            if !retried
                                && matches!(
                                    error.kind(),
                                    io::ErrorKind::ConnectionReset
                                        | io::ErrorKind::ConnectionAborted
                                        | io::ErrorKind::BrokenPipe
                                        | io::ErrorKind::UnexpectedEof
                                        | io::ErrorKind::TimedOut
                                ) =>
                        {
                            retried = true;
                            channel = connect().await?;
                        }
                        Err(error) => {
                            return Err(error)
                                .context("Cannot download result. Check status and registration");
                        }
                    }
                }
                match download.result() {
                    Some(text) if json => {
                        // serde_json escapes control chars inside strings.
                        println!("{}", serde_json::json!({ "receipt": receipt, "result": text }));
                    }
                    Some(text) => {
                        for line in text.lines() {
                            println!("{}", sanitize(line));
                        }
                    }
                    None => bail!("no result for receipt {}", sanitize(&receipt)),
                }
            }
        }
        Ok(())
    })
}

const RESULT_LIMIT: usize = 8 * 1024 * 1024;

/// Escape control/non-printable chars (ESC, CR, LF, ...) so remote data
/// cannot emit ANSI/OSC sequences or forge extra lines on the terminal.
fn sanitize(s: &str) -> String {
    let mut safe = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' | '"' | '\'' => safe.push(c),
            _ => safe.extend(c.escape_debug()),
        }
    }
    safe
}

fn print_view(receipt: &str, view: &TaskView, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(view)?);
    } else {
        println!("receipt: {}", sanitize(receipt));
        println!("status: {}", sanitize(&format!("{:?}", view.status)));
        println!("iterations: {}", view.iterations);
        println!("tokens: {}", view.tokens);
    }
    Ok(())
}

#[test]
fn discovery_delivery_backoff_caps_and_resets() {
    let mut backoff = DeliveryBackoff::default();
    for expected in [5, 10, 20, 40, 60, 60, 60] {
        assert_eq!(backoff.next_delay().as_secs(), expected);
    }
    backoff.reset();
    assert_eq!(backoff.next_delay().as_secs(), 5);
}
