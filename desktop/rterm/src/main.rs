//! Rterm owns the local PTY. The parent owns a private stdio control pipe.
use anyhow::{Context, Result};
use rterm_core::Size;
use rterm_pty::Pty;
use std::{
    io::{self, BufRead, Read, Write},
    thread,
    time::Duration,
};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let program = args.next().context("missing local shell")?;
    let mut pty = Pty::spawn(
        &program,
        &args.collect::<Vec<_>>(),
        Size { cols: 100, rows: 24 },
        Some(&std::env::current_dir()?),
    )?;
    let mut reader = pty.try_clone_reader()?;
    let control = pty.control();
    let (done, events) = std::sync::mpsc::channel();
    let reader_thread = thread::spawn(move || {
        let mut buf = [0u8; 16384];
        let mut out = io::stdout().lock();
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || out.write_all(&buf[..n]).and_then(|_| out.flush()).is_err() {
                break;
            }
        }
    });
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        let mut line = String::new();
        loop {
            line.clear();
            if !matches!(input.by_ref().take(524289).read_line(&mut line), Ok(1..=524288)) {
                break;
            }
            let Ok(command) = serde_json::from_str::<serde_json::Value>(&line) else { break };
            if let Some(data) = command["input"].as_str() {
                if let Err(e) = control.write_input(data.as_bytes()) {
                    eprintln!("{e}");
                    break;
                }
            } else if let (Some(cols @ 1..=1000), Some(rows @ 1..=1000)) =
                (command["cols"].as_u64(), command["rows"].as_u64())
            {
                let size = Size { cols: cols as u16, rows: rows as u16 };
                if control.resize(size).is_err() {
                    thread::sleep(Duration::from_millis(30));
                    if let Err(e) = control.resize(size) {
                        eprintln!("Resize failed: {e}");
                    }
                }
            } else {
                break;
            }
        }
        let _ = done.send(());
    });
    loop {
        if let Some(status) = pty.try_wait()? {
            for _ in 0..10 {
                if reader_thread.is_finished() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            std::process::exit(status.exit_code() as i32);
        }
        if events.recv_timeout(Duration::from_millis(80)).is_ok() {
            pty.kill()?;
            break;
        }
    }
    Ok(())
}
