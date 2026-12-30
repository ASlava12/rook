#[cfg(windows)]
mod sandbox;

pub fn isolated(worker: fn()) {
    #[cfg(windows)]
    {
        if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--profile-owner")) {
            let broker = std::env::args_os().nth(2).and_then(|a| a.to_str()?.parse::<u32>().ok());
            if !broker.is_some_and(|id| sandbox::own_profile(id).is_ok()) {
                std::process::exit(2);
            }
            return;
        }
        if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new("--worker")) {
            match sandbox::launch() {
                Ok(code) => std::process::exit(code as i32),
                Err(err) => {
                    eprintln!("sandbox: {err}");
                    std::process::exit(2)
                }
            }
        }
        if !sandbox::contained() {
            eprintln!("sandbox: missing containment");
            std::process::exit(2)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = worker;
        eprintln!("unsupported platform");
        std::process::exit(2)
    }
    #[cfg(windows)]
    worker();
}
