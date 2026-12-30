//! Windows logon and Linux systemd companion. Keeps the bridge strictly tied to this daemon's lifetime.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#[cfg(not(any(windows, target_os = "linux")))]
fn main() {}
#[cfg(any(windows, target_os = "linux"))]
fn main() {
    if let Err(e) = host::run() {
        eprintln!("{e}");
        std::process::exit(1)
    }
}

#[cfg(any(windows, target_os = "linux"))]
mod host {
    use anyhow::{Context, Result, ensure};
    use iroh::SecretKey;
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    #[cfg(windows)]
    use std::ptr::{null, null_mut};
    use std::{
        io::{BufRead, BufReader, Write},
        net::{Ipv4Addr, SocketAddr},
        path::PathBuf,
        process::{Command, Stdio},
        time::Duration,
    };
    #[cfg(windows)]
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

    #[cfg(windows)]
    fn dpapi(mut data: Vec<u8>, protect: bool) -> Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len().try_into()?, pbData: data.as_mut_ptr() };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: data lives through the call. DPAPI allocates the result with LocalAlloc.
        unsafe {
            let ok = if protect {
                CryptProtectData(
                    &input,
                    null(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    null_mut(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData.cast());
            Ok(bytes)
        }
    }
    #[cfg(windows)]
    fn key(private: bool) -> Result<SecretKey> {
        stored_key(if private { "private-endpoint.dpapi" } else { "endpoint.dpapi" })
    }
    #[cfg(windows)]
    fn stored_key(filename: &str) -> Result<SecretKey> {
        let root = PathBuf::from(
            std::env::var_os("ROOK_CONFIG_DIR")
                .or_else(|| std::env::var_os("LOCALAPPDATA"))
                .context("profile")?,
        )
        .join("RookNetwork");
        std::fs::create_dir_all(&root)?;
        let file = root.join(filename);
        if !file.try_exists()? {
            let data = dpapi(SecretKey::generate().to_bytes().to_vec(), true)?;
            let mut out = std::fs::File::create_new(&file)?;
            out.write_all(&data)?;
            out.sync_all()?;
        }
        ensure!(file.metadata()?.len() < 4096, "invalid key");
        Ok(SecretKey::from_bytes(
            &dpapi(std::fs::read(file)?, false)?.try_into().map_err(|_| anyhow::anyhow!("bad key"))?,
        ))
    }
    #[cfg(windows)]
    fn stun() -> Result<bool> {
        use std::net::{ToSocketAddrs, UdpSocket};
        let server =
            "stun.cloudflare.com:3478".to_socket_addrs()?.find(|a| a.is_ipv4()).context("STUN DNS")?;
        let udp = UdpSocket::bind("0.0.0.0:0")?;
        let external = stunclient::StunClient::new(server)
            .set_timeout(Duration::from_secs(3))
            .query_external_address(&udp)?;
        Ok(external.port() != udp.local_addr()?.port())
    }
    #[cfg(target_os = "linux")]
    fn key(private: bool) -> Result<SecretKey> {
        let root = PathBuf::from(
            std::env::var_os("STATE_DIRECTORY")
                .context("set STATE_DIRECTORY to a private absolute directory")?,
        );
        linux_key(&root, if private { "private-endpoint.key" } else { "endpoint.key" })
    }

    #[cfg(target_os = "linux")]
    fn linux_key(root: &std::path::Path, filename: &str) -> Result<SecretKey> {
        use std::{
            fs::OpenOptions,
            io::Read,
            os::unix::fs::{MetadataExt, OpenOptionsExt},
        };
        // The user manager provisions this directory. Never use a workspace,
        // a shared home, or a group-readable key as the network identity.
        let dir = root.symlink_metadata()?;
        // SAFETY: geteuid has no arguments or preconditions.
        let uid = unsafe { libc::geteuid() };
        ensure!(
            root.is_absolute() && dir.is_dir() && dir.uid() == uid && dir.mode() & 0o077 == 0,
            "expected private state directory (0700)"
        );
        let file = root.join(filename);
        match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file) {
            Ok(mut out) => {
                let key = SecretKey::generate();
                out.write_all(&key.to_bytes())?;
                out.sync_all()?;
                std::fs::File::open(root)?.sync_all()?;
                Ok(key)
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let mut input = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(file)?;
                let meta = input.metadata()?;
                ensure!(
                    meta.is_file()
                        && meta.uid() == uid
                        && meta.nlink() == 1
                        && meta.mode() & 0o077 == 0
                        && meta.len() == 32,
                    "invalid or exposed endpoint key"
                );
                let mut bytes = [0; 32];
                input.read_exact(&mut bytes)?;
                Ok(SecretKey::from_bytes(&bytes))
            }
            Err(e) => Err(e.into()),
        }
    }

    fn chat_args(cmd: &mut Command, args: &[String]) {
        // A logon entry can outlive a pairing. Never restore chat privileges.
        if args.iter().any(|a| a == "--logon") {
            return;
        }
        if let Some(id) = args.iter().find_map(|s| s.strip_prefix("--file-device=")) {
            cmd.arg(format!("--controller-file-device={id}"));
        }
        if let Some(id) = args.iter().find_map(|s| s.strip_prefix("--chat-device=")) {
            cmd.arg(format!("--controller-chat-device={id}"));
            for flag in ["manage-chats", "stop-chats", "continue-chats", "chat-approvals"] {
                if args.iter().any(|a| a.strip_prefix("--") == Some(flag)) {
                    cmd.arg(format!("--controller-{flag}"));
                }
            }
        }
    }

    #[test]
    fn chat_args_are_scoped_to_manual_pair_selection() {
        let mut args = vec!["--file-device=abc".into()];
        let mut cmd = Command::new("rookd");
        chat_args(&mut cmd, &args);
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["--controller-file-device=abc"]);
        args.push("--logon".into());
        let mut login = Command::new("rookd");
        chat_args(&mut login, &args);
        assert_eq!(login.get_args().count(), 0);
        for flag in ["manage-chats", "stop-chats", "continue-chats", "chat-approvals"] {
            let mut args = vec![format!("--{flag}")];
            let mut cmd = Command::new("rookd");
            chat_args(&mut cmd, &args);
            assert_eq!(cmd.get_args().count(), 0);
            args.push("--chat-device=abc".into());
            chat_args(&mut cmd, &args);
            assert_eq!(
                cmd.get_args().collect::<Vec<_>>(),
                ["--controller-chat-device=abc", &format!("--controller-{flag}")]
            );
            args.push("--logon".into());
            let mut login = Command::new("rookd");
            chat_args(&mut login, &args);
            assert_eq!(login.get_args().count(), 0);
        }
    }

    fn relay_arg(args: &[String]) -> Result<Option<&str>> {
        let mut values = args.iter().filter(|v| v.starts_with("--relay"));
        let Some(arg) = values.next() else { return Ok(None) };
        let raw = arg.strip_prefix("--relay=").context("expected --relay=https://host")?;
        ensure!(
            values.next().is_none()
                && !args.iter().any(|v| v == "--internet" || v.starts_with("--bootstrap") || v == "stun"),
            "private relay cannot use public discovery"
        );
        rook_bridge::private_relay(raw)?;
        Ok(Some(raw))
    }

    #[tokio::main(worker_threads = 2)]
    pub async fn run() -> Result<()> {
        let args = std::env::args().skip(1).collect::<Vec<_>>();
        if matches!(
            args.first().map(String::as_str),
            Some("memory-id" | "memory-offer" | "memory-pull" | "memory-host" | "memory-join")
        ) {
            let scope = args.get(1).context("missing scope")?;
            ensure!(scope.len() == 64 && scope.bytes().all(|v| v.is_ascii_hexdigit()), "invalid scope");
            #[cfg(windows)]
            let secret = stored_key(&format!("memory-{scope}.dpapi"))?;
            #[cfg(target_os = "linux")]
            let secret = linux_key(
                &PathBuf::from(
                    std::env::var_os("STATE_DIRECTORY").context("missing private state directory")?,
                ),
                &format!("memory-{scope}.key"),
            )?;
            if args[0] == "memory-id" {
                println!("{}", secret.public());
                return Ok(());
            }
            return rook_bridge::memory::exchange(&args, secret).await;
        }
        if args.first().is_some_and(|arg| arg == "revocation-pipe") {
            ensure!(args.len() == 2, "expected one revocation endpoint");
            let (addr, url) = rook_bridge::destination(&args[1])?;
            let endpoint = match url {
                Some(relay) => rook_bridge::private_endpoint(None, relay).await?,
                None => rook_bridge::endpoint(None, None).await?,
            };
            return rook_bridge::revocation_pipe(&endpoint, addr).await;
        }
        let relay = relay_arg(&args)?;
        let internet = relay.is_some() || args.iter().any(|a| a == "--internet");
        if args.first().is_some_and(|a| a == "id") {
            println!("{}", key(false)?.public());
            return Ok(());
        }
        #[cfg(windows)]
        if args.first().is_some_and(|a| a == "stun") {
            println!("{}", if stun()? { "mapped" } else { "open" });
            return Ok(());
        }
        let mut ip: Ipv4Addr = args.first().context("missing address")?.parse()?;
        ensure!(!ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast(), "invalid interface");
        let boot = args
            .iter()
            .find_map(|s| s.strip_prefix("--bootstrap="))
            .map(str::parse::<SocketAddr>)
            .transpose()?;
        if args.iter().any(|a| a == "--logon") {
            for _ in 0..15 {
                if std::net::UdpSocket::bind((ip, 0)).is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            if std::net::UdpSocket::bind((ip, 0)).is_err() {
                ensure!(internet, "interface unavailable");
                ip = Ipv4Addr::LOCALHOST;
            }
        }
        let target = SocketAddr::from((ip, 9030));
        let ep = if let Some(raw) = relay {
            Some(rook_bridge::private_endpoint(Some(key(true)?), rook_bridge::private_relay(raw)?).await?)
        } else if internet {
            Some(rook_bridge::endpoint(Some(key(false)?), boot).await?)
        } else {
            None
        };
        let descriptor = ep.as_ref().map(|ep| match relay {
            Some(url) => format!("{}@{url}", ep.id()),
            None => ep.id().to_string(),
        });
        let mut cmd = Command::new(
            std::env::current_exe()?.with_file_name(format!("rookd{}", std::env::consts::EXE_SUFFIX)),
        );
        #[cfg(windows)]
        cmd.args(["--bind", "127.0.0.1", "--port", "0"]);
        #[cfg(target_os = "linux")]
        cmd.arg("--controller-only");
        cmd.args(["--controller-bind", &target.to_string()]);
        if let Some(peer) = &descriptor {
            cmd.arg(format!("--controller-peer={peer}"));
        }
        chat_args(&mut cmd, &args);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);
        let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn()?;
        let output = child.stdout.take().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let mut ready = Some(tx);
            let mut bound = false;
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if line == format!("rook controller: {target}") {
                    bound = true;
                }
                #[cfg(windows)]
                let started = line.starts_with("rook API:");
                #[cfg(target_os = "linux")]
                let started = line == "rook controller ready";
                if bound
                    && started
                    && let Some(s) = ready.take()
                {
                    let _ = s.send(line);
                }
            }
        });
        let Ok(Ok(status_line)) = tokio::time::timeout(Duration::from_secs(15), rx).await else {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("controller unavailable")
        };
        if let (Some(ep), Some(peer)) = (ep, descriptor) {
            let _ = writeln!(std::io::stdout(), "rook network: {peer}");
            tokio::spawn(rook_bridge::serve(ep, target));
        }
        let _ = writeln!(std::io::stdout(), "rook controller: {target}\n{status_line}");
        let _ = std::io::stdout().flush();
        let status = tokio::task::spawn_blocking(move || child.wait()).await??;
        ensure!(status.success(), "rookd exited with {status}");
        Ok(())
    }
    #[test]
    fn private_and_public_options_are_exclusive() {
        let arg = String::from("--relay=https://relay.example:443");
        assert_eq!(relay_arg(std::slice::from_ref(&arg)).unwrap(), Some("https://relay.example:443"));
        for bad in ["--internet", "--bootstrap=127.0.0.1:99", "--relay=https://other", "stun"] {
            assert!(relay_arg(&[arg.clone(), bad.into()]).is_err());
        }
    }
    #[cfg(windows)]
    #[test]
    fn protect_roundtrip() {
        let data = vec![71; 32];
        let encoded = dpapi(data.clone(), true).unwrap();
        assert_ne!(encoded, data);
        assert_eq!(dpapi(encoded, false).unwrap(), data);
    }
}
