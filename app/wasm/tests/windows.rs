#![cfg(windows)]
use std::{
    io::Write,
    process::{Command, Output, Stdio},
};

fn invoke(code: &[u8], args: &[&str], remove_temp: bool) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rook-wasm"));
    if remove_temp {
        cmd.env_remove("TEMP");
    }
    let mut child =
        cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut frame = (code.len() as u32).to_le_bytes().to_vec();
    frame.extend(code);
    frame.extend(b"# test\nbody");
    let _ = child.stdin.take().unwrap().write_all(&frame);
    child.wait_with_output().unwrap()
}

const SAMPLE: &[u8] = include_bytes!("../../assets/outline.wasm");

#[test]
fn required_containment_is_verified_inside_the_worker() {
    let output = invoke(SAMPLE, &[], false);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"# test\n");
    for output in [invoke(SAMPLE, &["--worker"], false), invoke(SAMPLE, &[], true)] {
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty());
        assert!(output.stderr.starts_with(b"sandbox:"));
    }
}

#[test]
fn restricted_process_still_enforces_wasm_limits() {
    let module=wat::parse_str(r#"(module (memory (export "memory") 1) (func (export "rook_text_v1") (param i32) (result i32) (loop br 0) unreachable))"#).unwrap();
    let output = invoke(&module, &[], false);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "trap");
}

// Keep both brokers waiting on stdin so that the test controls their lifetimes.
#[test]
fn crash_cleanup_preserves_the_other_live_container() {
    use std::{
        path::PathBuf,
        thread,
        time::{Duration, Instant},
    };
    fn held() -> std::process::Child {
        Command::new(env!("CARGO_BIN_EXE_rook-wasm"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }
    fn profile(id: u32) -> PathBuf {
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("Packages");
        let prefix = format!("rook.text.{id}.");
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if let Some(item) = std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .find(|e| e.file_name().to_string_lossy().to_ascii_lowercase().starts_with(&prefix))
            {
                return item.path();
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("profile did not appear for broker {id}")
    }
    let mut first = held();
    let mut second = held();
    let one = profile(first.id());
    let two = profile(second.id());
    thread::sleep(Duration::from_millis(150));
    first.kill().unwrap();
    first.wait().unwrap();
    let start = Instant::now();
    while one.exists() && start.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(20));
    }
    let cleaned = !one.exists();
    assert!(two.exists());
    let mut frame = (SAMPLE.len() as u32).to_le_bytes().to_vec();
    frame.extend(SAMPLE);
    frame.extend(b"# live\nskip");
    second.stdin.take().unwrap().write_all(&frame).unwrap();
    let output = second.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"# live\n");
    assert!(!two.exists());
    assert!(cleaned, "profile left after launcher was killed: {one:?}");
}

// This copy of the test harness waits until the parent has assigned it to a
// private job. Its descendants inherit the job, including the profile owner.
#[test]
#[ignore]
fn job_fixture() {
    use std::io::Read;
    if std::env::var_os("ROOK_TEST_JOB").is_none() {
        return;
    }
    std::io::stdin().read_exact(&mut [0u8]).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rook-wasm"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut frame = (SAMPLE.len() as u32).to_le_bytes().to_vec();
    frame.extend(SAMPLE);
    frame.extend(b"# held\n");
    child.stdin.as_mut().unwrap().write_all(&frame).unwrap();
    let _held = child.stdin.take().unwrap();
    let _ = child.wait();
}

#[test]
fn recover_after_entire_job_is_terminated() {
    use std::{
        fs,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        path::PathBuf,
        ptr::{null, null_mut},
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::System::JobObjects::*;
    let root = std::env::current_dir().unwrap().join("target").join(format!("job-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let leases = root.join("Rook/container-leases-v1");
    let packages = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("Packages");
    // SAFETY: private unnamed job and live, locally owned process handles.
    let job = unsafe {
        let raw = CreateJobObjectW(null(), null());
        assert!(!raw.is_null());
        OwnedHandle::from_raw_handle(raw)
    };
    let mut harness = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "job_fixture"])
        .env("ROOK_TEST_JOB", "1")
        .env("LOCALAPPDATA", &root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // SAFETY: both handles remain live until the process exits.
    assert_ne!(unsafe { AssignProcessToJobObject(job.as_raw_handle(), harness.as_raw_handle()) }, 0);
    harness.stdin.as_mut().unwrap().write_all(b"!").unwrap();
    let start = Instant::now();
    let (marker, package) = loop {
        if let Ok(entries) = fs::read_dir(&leases)
            && let Some(entry) = entries.flatten().next()
        {
            let package = packages.join(entry.file_name());
            if package.exists() {
                break (entry.path(), package);
            }
        }
        assert!(start.elapsed() < Duration::from_secs(3), "fixture failed to create profile");
        thread::sleep(Duration::from_millis(10));
    };
    // A console host can also join the job. Count only our module executable.
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    loop {
        #[repr(C)]
        struct Members {
            assigned: u32,
            listed: u32,
            ids: [usize; 32],
        }
        let mut members = Members { assigned: 0, listed: 0, ids: [0; 32] };
        // SAFETY: the variable-length process list fits in the supplied buffer on success.
        assert_ne!(
            unsafe {
                QueryInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectBasicProcessIdList,
                    (&raw mut members).cast(),
                    size_of_val(&members) as u32,
                    null_mut(),
                )
            },
            0
        );
        let workers = members.ids[..members.listed as usize]
            .iter()
            .filter(|&&id| {
                // SAFETY: each opened handle is owned. Windows writes at most len UTF-16 units.
                unsafe {
                    let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id as u32);
                    if raw.is_null() {
                        return false;
                    }
                    let handle = OwnedHandle::from_raw_handle(raw);
                    let mut path = [0u16; 2048];
                    let mut len = path.len() as u32;
                    QueryFullProcessImageNameW(handle.as_raw_handle(), 0, path.as_mut_ptr(), &mut len) != 0
                        && String::from_utf16_lossy(&path[..len as usize]).ends_with(r"\rook-wasm.exe")
                }
            })
            .count();
        if workers == 3 {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(3), "expected broker, owner and worker, got {workers}");
        thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: this job includes only the test harness and its descendants.
    assert_ne!(unsafe { TerminateJobObject(job.as_raw_handle(), 77) }, 0);
    let status = harness.wait().unwrap();
    assert_eq!(status.code(), Some(77));

    assert!(marker.exists() && package.exists());
    let sentinel = leases.join("unrelated");
    fs::write(&sentinel, b"keep").unwrap();
    let mut next = Command::new(env!("CARGO_BIN_EXE_rook-mail"))
        .env("LOCALAPPDATA", &root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    next.stdin.take().unwrap().write_all(b"Subject: recovered\r\n\r\nok").unwrap();
    let result = next.wait_with_output().unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(!marker.exists() && !package.exists());
    assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
    fs::remove_file(sentinel).unwrap();
    fs::remove_dir(&leases).unwrap();
    fs::remove_dir(root.join("Rook")).unwrap();
    fs::remove_dir(root).unwrap();
}

#[test]
fn unavailable_profile_storage_refuses_every_worker() {
    // A regular file in place of the writable root makes directory creation
    // impossible without modifying the current user's permissions.
    for exe in [
        env!("CARGO_BIN_EXE_rook-wasm"),
        env!("CARGO_BIN_EXE_rook-mail"),
        env!("CARGO_BIN_EXE_rook-reader"),
        env!("CARGO_BIN_EXE_rook-office"),
    ] {
        let out = Command::new(exe)
            .env("LOCALAPPDATA", std::env::current_exe().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
            .wait_with_output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{exe}: {out:?}");
        assert!(out.stderr.starts_with(b"sandbox:"));
        assert!(out.stdout.is_empty());
    }
}
