//! Windows launcher. The broker never parses guest input and retains the only
//! job handle. Attaching the job at creation avoids a gap on broker termination.
use std::{
    fs::{self, OpenOptions},
    io::{self, BufRead, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    os::windows::process::CommandExt,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr::{null, null_mut},
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{
        Isolation::{
            CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
        },
        *,
    },
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FILE_TYPE_PIPE, GetFileType,
    },
    System::{Console::*, JobObjects::*, Threading::*},
};
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

struct Sid(PSID);
impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: single owner of the valid SID returned by userenv.
        unsafe {
            FreeSid(self.0);
        }
    }
}
struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: storage and referenced data outlive the initialized list.
        unsafe { DeleteProcThreadAttributeList(self.0) }
    }
}

fn required_limits() -> JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_PROCESS_MEMORY
        | JOB_OBJECT_LIMIT_PROCESS_TIME;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    limits.BasicLimitInformation.PerProcessUserTimeLimit = 30_000_000;
    limits.ProcessMemoryLimit = 128 * 1024 * 1024;
    limits
}

pub fn contained() -> bool {
    // SAFETY: valid pseudo process handle, owned token, fixed DWORD buffers.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut app = 0u32;
        let mut size = 0;
        let mut capabilities = TOKEN_GROUPS::default();
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let expected = required_limits();
        let required = expected.BasicLimitInformation;
        let mut in_job = 0;
        GetTokenInformation(token.as_raw_handle(), TokenIsAppContainer, (&raw mut app).cast(), 4, &mut size)
            != 0
            && size == 4
            && app == 1
            && IsProcessInJob(GetCurrentProcess(), null_mut(), &mut in_job) != 0
            && in_job != 0
            && GetTokenInformation(
                token.as_raw_handle(),
                TokenCapabilities,
                (&raw mut capabilities).cast(),
                size_of_val(&capabilities) as u32,
                &mut size,
            ) != 0
            && capabilities.GroupCount == 0
            && QueryInformationJobObject(
                null_mut(),
                JobObjectExtendedLimitInformation,
                (&raw mut limits).cast(),
                size_of_val(&limits) as u32,
                null_mut(),
            ) != 0
            && limits.BasicLimitInformation.LimitFlags & required.LimitFlags == required.LimitFlags
            && limits.BasicLimitInformation.ActiveProcessLimit == 1
            && limits.BasicLimitInformation.PerProcessUserTimeLimit == required.PerProcessUserTimeLimit
            && limits.ProcessMemoryLimit == expected.ProcessMemoryLimit
    }
}

// Empty files record only the private container name, never module data.
// The owner and broker hold shared handles. Windows releases both on a crash.
// Never enumerate or delete arbitrary Windows package directories.
fn leases() -> io::Result<PathBuf> {
    let path = PathBuf::from(
        std::env::var_os("LOCALAPPDATA").ok_or_else(|| io::Error::other("missing LOCALAPPDATA"))?,
    );
    if !path.is_absolute() {
        return Err(io::Error::other("invalid profile root"));
    }
    Ok(path.join("Rook").join("container-leases-v1"))
}

fn profile_label(label: &str) -> bool {
    let Some(rest) = label.strip_prefix("Rook.Text.") else { return false };
    let mut parts = rest.split('.');
    [10, 10, 20].into_iter().all(|n| {
        parts.next().is_some_and(|s| !s.is_empty() && s.len() <= n && s.bytes().all(|b| b.is_ascii_digit()))
    }) && parts.next().is_none()
}

fn recover(dir: &Path) -> io::Result<()> {
    let mut count = 0;
    for entry in fs::read_dir(dir)?.flatten() {
        let file = entry.file_name();
        let Some(label) = file.to_str().filter(|s| profile_label(s)) else { continue };
        let path = entry.path();
        // Exclusive access fails if another owner, broker or cleaner is active.
        let Ok(lock) = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
        else {
            continue;
        };
        let meta = lock.metadata()?;
        if !meta.is_file() || meta.len() != 0 || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            continue;
        }
        let name: Vec<u16> = label.encode_utf16().chain([0]).collect();
        // SAFETY: strictly validated, NUL-terminated private profile name.
        let hr = unsafe { DeleteAppContainerProfile(name.as_ptr()) };
        drop(lock);
        if hr >= 0 {
            let _ = fs::remove_file(path);
        }
        count += 1;
        if count == 16 {
            break;
        }
    }
    Ok(())
}

// The profile owner runs outside the worker job. Its only input is a private
// lifetime pipe. EOF also arrives on TerminateProcess, when Drop cannot run.
// A caller can never supply the name of a profile to delete.
pub fn own_profile(broker: u32) -> io::Result<()> {
    let label = format!(
        "Rook.Text.{broker}.{}.{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
    );
    let name: Vec<u16> = label.encode_utf16().chain([0]).collect();
    let dir = leases()?;
    fs::create_dir_all(&dir)?;
    recover(&dir)?;
    let path = dir.join(&label);
    let lease =
        OpenOptions::new().write(true).read(true).create_new(true).share_mode(FILE_SHARE_READ).open(&path)?;
    let mut raw = null_mut();
    // SAFETY: NUL-terminated UTF-16 label and writable SID out parameter.
    let hr = unsafe {
        CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), null(), 0, &mut raw)
    };
    if hr < 0 {
        drop(lease);
        let _ = fs::remove_file(&path);
        return Err(io::Error::other(format!("container profile {hr:x}")));
    }
    if !raw.is_null() {
        drop(Sid(raw));
    }
    let mut ready = io::stdout().lock();
    if writeln!(ready, "{label}").and_then(|_| ready.flush()).is_ok() {
        let _ = io::stdin().read(&mut [0u8; 1]);
    }
    // A dying worker can briefly retain handles to the profile.
    for attempt in 0..=12 {
        // SAFETY: only called after we created this unique profile successfully.
        let hr = unsafe { DeleteAppContainerProfile(name.as_ptr()) };
        if hr >= 0 {
            drop(lease);
            let _ = fs::remove_file(&path);
            return Ok(());
        }
        if attempt == 12 {
            return Err(io::Error::other(format!("profile cleanup {hr:x}")));
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    unreachable!()
}

pub fn launch() -> io::Result<u32> {
    let id = std::process::id();
    let mut owner = Command::new(std::env::current_exe()?)
        .arg("--profile-owner")
        .arg(id.to_string())
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result = (|| {
        let mut line = String::new();
        let reply = owner.stdout.take().ok_or_else(|| io::Error::other("missing profile pipe"))?;
        io::BufReader::new(reply.take(128)).read_line(&mut line)?;
        let prefix = format!("Rook.Text.{id}.{}.", owner.id());
        if !line.trim_end().starts_with(&prefix) || !profile_label(line.trim_end()) {
            return Err(io::Error::other("profile owner unavailable"));
        }
        let name: Vec<u16> = line.trim_end().encode_utf16().chain([0]).collect();
        let _lease = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(leases()?.join(line.trim_end()))?;
        start_isolated(&name)
    })();
    drop(owner.stdin.take());
    if !owner.wait()?.success() {
        return Err(io::Error::other("profile lifecycle failed"));
    }
    result
}

fn start_isolated(name: &[u16]) -> io::Result<u32> {
    let exe = std::env::current_exe()?;
    let path: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut cmd: Vec<u16> = std::iter::once(b'"' as u16)
        .chain(exe.as_os_str().encode_wide())
        .chain("\" --worker\0".encode_utf16())
        .collect();
    // SAFETY: pointers into local variables remain live through CreateProcessW;
    // the attribute buffer is pointer-aligned and sized by Windows. The launcher
    // is single-threaded, spawns once and exits immediately after the child.
    unsafe {
        let mut raw = null_mut();
        let hr = DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut raw);
        if hr < 0 || raw.is_null() {
            return Err(io::Error::other(format!("container SID {hr:x}")));
        }
        let sid = Sid(raw);
        let caps = SECURITY_CAPABILITIES { AppContainerSid: sid.0, ..Default::default() };
        let handle = CreateJobObjectW(null(), null());
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(handle);
        let limits = required_limits();
        check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        ))?;
        let pipes =
            [GetStdHandle(STD_INPUT_HANDLE), GetStdHandle(STD_OUTPUT_HANDLE), GetStdHandle(STD_ERROR_HANDLE)];
        for pipe in pipes {
            if GetFileType(pipe) != FILE_TYPE_PIPE {
                return Err(io::Error::other("expected three pipes"));
            }
            check(SetHandleInformation(pipe, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT))?;
        }
        let mut bytes = 0;
        InitializeProcThreadAttributeList(null_mut(), 3, 0, &mut bytes);
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let list = buffer.as_mut_ptr().cast();
        check(InitializeProcThreadAttributeList(list, 3, 0, &mut bytes))?;
        let attrs = Attributes(list);
        for (key, value, size) in [
            (PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, (&raw const caps).cast(), size_of_val(&caps)),
            (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, pipes.as_ptr().cast(), size_of_val(&pipes)),
            (PROC_THREAD_ATTRIBUTE_JOB_LIST, (&raw const handle).cast(), size_of_val(&handle)),
        ] {
            check(UpdateProcThreadAttribute(attrs.0, 0, key as usize, value, size, null_mut(), null()))?;
        }
        let mut start = STARTUPINFOEXW::default();
        start.StartupInfo.cb = size_of_val(&start) as u32;
        start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        start.StartupInfo.hStdInput = pipes[0];
        start.StartupInfo.hStdOutput = pipes[1];
        start.StartupInfo.hStdError = pipes[2];
        start.lpAttributeList = attrs.0;
        let mut info = PROCESS_INFORMATION::default();
        let mut env = Vec::new();
        for key in ["LOCALAPPDATA", "SystemRoot", "TEMP", "TMP", "USERPROFILE"] {
            let value = std::env::var_os(key)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| io::Error::other(format!("missing {key}")))?;
            env.extend(key.encode_utf16().chain([b'=' as u16]).chain(value.encode_wide()).chain([0]));
        }
        env.push(0);
        check(CreateProcessW(
            path.as_ptr(),
            cmd.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            env.as_ptr().cast(),
            null(),
            &start.StartupInfo,
            &mut info,
        ))
        .map_err(|e| io::Error::other(format!("create: {e}")))?;
        let process = OwnedHandle::from_raw_handle(info.hProcess);
        drop(OwnedHandle::from_raw_handle(info.hThread));
        if WaitForSingleObject(process.as_raw_handle(), 4500) != WAIT_OBJECT_0 {
            return Err(io::Error::other("worker timeout"));
        }
        let mut rc = 0;
        check(GetExitCodeProcess(process.as_raw_handle(), &mut rc))?;
        Ok(rc)
    }
}
