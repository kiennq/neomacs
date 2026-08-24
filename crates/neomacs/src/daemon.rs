//! Display-free daemon process lifecycle. Lisp startup.el remains responsible
//! for loading init files, starting the ordinary server and announcing readiness.

use neovm_core::emacs_core::eval::DaemonNotifier;
use std::ffi::OsString;
use std::time::Duration;

const DAEMON_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Options {
    pub(super) background: bool,
    pub(super) name: Option<String>,
}

pub(super) fn parse_option(arg: &str) -> Option<Options> {
    let (flag, name) = arg
        .split_once('=')
        .map_or((arg, None), |(flag, name)| (flag, Some(name)));
    for (short, long, minimum, background) in [
        ("-daemon", "--daemon", 5, true),
        ("-bg-daemon", "--bg-daemon", 10, true),
        ("-fg-daemon", "--fg-daemon", 10, false),
    ] {
        if flag == short
            || flag.starts_with("--") && flag.len() >= minimum && long.starts_with(flag)
        {
            return Some(Options {
                background,
                name: name.filter(|name| !name.is_empty()).map(str::to_owned),
            });
        }
    }
    None
}

fn restart_args(args: &[OsString]) -> Vec<OsString> {
    let mut restarted = Vec::with_capacity(args.len().saturating_sub(1));
    let mut index = 1;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            restarted.extend_from_slice(&args[index..]);
            break;
        }
        if let Some(options) = arg.to_str().and_then(parse_option) {
            restarted.push(options.name.map_or_else(
                || OsString::from("--fg-daemon"),
                |name| OsString::from(format!("--fg-daemon={name}")),
            ));
            index += 1;
        } else {
            let operands = arg
                .to_str()
                .and_then(super::args::classify_standard_arg)
                .map_or(0, |matched| matched.operands);
            let end = (index + 1 + operands).min(args.len());
            restarted.extend_from_slice(&args[index..end]);
            index = end;
        }
    }
    restarted
}

/// Called before starting any runtime threads. Background startup uses a
/// close-on-exec socketpair on Unix or a named manual-reset event on Windows.
///
/// # Safety
/// The caller must ensure no other threads exist in the current process
/// (required by `std::env::remove_var` and `libc::fork`).
#[cfg(unix)]
pub(super) unsafe fn prepare(options: Option<&Options>) -> Result<Option<DaemonNotifier>, String> {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    let Some(options) = options else {
        return Ok(None);
    };
    // Retain the forked daemon until this sole startup owner reaps it.
    neovm_core::emacs_core::callproc::retain_child_exit_status()
        .map_err(|error| error.to_string())?;
    if !options.background {
        // Explicit inherited foreground handshakes remain supported. Ordinary
        // automatic clients use the background launcher instead.
        let Some(raw) = std::env::var_os("NEOMACS_DAEMON_NOTIFY_FD") else {
            return Ok(None);
        };
        // SAFETY: main calls prepare before starting any runtime threads.
        unsafe { std::env::remove_var("NEOMACS_DAEMON_NOTIFY_FD") };
        let fd = raw
            .to_str()
            .and_then(|raw| raw.parse::<i32>().ok())
            .filter(|fd| *fd > libc::STDERR_FILENO)
            .ok_or("invalid daemon readiness descriptor")?;
        // SAFETY: fcntl duplicates an inherited descriptor without taking
        // ownership of it; an invalid descriptor reports EBADF.
        let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
        if duplicate < 0 {
            return Err(format!(
                "cannot duplicate daemon readiness descriptor {fd}: {}",
                std::io::Error::last_os_error()
            ));
        }
        use std::os::fd::FromRawFd;
        // SAFETY: fcntl returned a fresh descriptor owned by this function.
        let mut notify = unsafe { UnixStream::from_raw_fd(duplicate) };
        notify
            .peer_addr()
            .map_err(|error| format!("invalid daemon readiness socket descriptor {fd}: {error}"))?;
        // SAFETY: fd is the dedicated inherited socket, validated above.
        unsafe { libc::close(fd) };
        return Ok(Some(Box::new(move || {
            notify
                .write_all(b"\n")
                .map_err(|error| format!("I/O error during daemon initialization: {error}"))
        })));
    }
    // Automatic startup transfers the endpoint lock to this launcher before
    // the requester can abandon its wait.
    // SAFETY: caller guarantees this process is single-threaded.
    let startup_lock = unsafe { inherited_startup_lock() }?;
    let (mut parent, mut child) = UnixStream::pair().map_err(|error| error.to_string())?;
    // SAFETY: this is the early, single-threaded startup boundary.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    if pid > 0 {
        drop(child);
        let mut ready = [0];
        let result = parent.read_exact(&mut ready);
        if result.is_ok() && ready == [b'\n'] {
            drop(startup_lock);
            std::process::exit(0);
        }
        let status = settle_failed_child(pid);
        return Err(format!(
            "daemon failed to initialize: {result:?}, notification {ready:?}; {status}"
        ));
    }
    drop(startup_lock);
    drop(parent);
    // SAFETY: a newly forked child is not a process group leader.
    if unsafe { libc::setsid() } < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(Some(Box::new(move || {
        let null = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/null")
            .map_err(|error| error.to_string())?;
        for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
            // SAFETY: null is an open descriptor, and fd is a standard fd.
            if unsafe { libc::dup2(null.as_raw_fd(), fd) } < 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
        }
        child
            .write_all(b"\n")
            .map_err(|error| format!("I/O error during daemon initialization: {error}"))
    })))
}

/// # Safety
/// The caller must ensure no other threads exist in the process.
#[cfg(unix)]
unsafe fn inherited_startup_lock() -> Result<Option<std::fs::File>, String> {
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::MetadataExt;
    let Some(raw) = std::env::var_os("NEOMACS_DAEMON_LOCK_FD") else {
        return Ok(None);
    };
    // SAFETY: prepare runs before runtime threads or Lisp subprocesses.
    unsafe { std::env::remove_var("NEOMACS_DAEMON_LOCK_FD") };
    let fd = raw
        .to_str()
        .and_then(|raw| raw.parse::<i32>().ok())
        .filter(|fd| *fd > libc::STDERR_FILENO)
        .ok_or("invalid daemon startup lock descriptor")?;
    // SAFETY: duplicate the inherited capability without taking ownership of
    // an unvalidated descriptor number.
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if duplicate < 0 {
        return Err(format!(
            "cannot duplicate daemon startup lock descriptor {fd}: {}",
            std::io::Error::last_os_error()
        ));
    }
    let lock = unsafe { std::fs::File::from_raw_fd(duplicate) };
    let metadata = lock.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || metadata.mode() & 0o077 != 0
    {
        return Err("unsafe inherited daemon startup lock".into());
    }
    // SAFETY: the validated dedicated inherited capability is now duplicated.
    unsafe { libc::close(fd) };
    Ok(Some(lock))
}

#[cfg(unix)]
fn settle_failed_child(pid: libc::pid_t) -> String {
    let mut status = 0;
    loop {
        let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if result == pid {
            return format!("child wait status {status}");
        }
        if result == 0 {
            unsafe { libc::kill(pid, libc::SIGKILL) };
            break;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return format!("cannot retain failed child: {error}");
        }
    }
    loop {
        if unsafe { libc::waitpid(pid, &mut status, 0) } == pid {
            return format!("child wait status {status}");
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return format!("cannot reap failed child: {error}");
        }
    }
}

/// # Safety
/// The caller must keep process startup single-threaded.
#[cfg(windows)]
pub(super) unsafe fn prepare(options: Option<&Options>) -> Result<Option<DaemonNotifier>, String> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CreateEventW, DETACHED_PROCESS, EVENT_MODIFY_STATE, OpenEventW,
        SetEvent, WaitForMultipleObjects,
    };

    let Some(options) = options else {
        return Ok(None);
    };
    if !options.background {
        let Some(raw) = std::env::var_os("NEOMACS_DAEMON_READY_EVENT") else {
            return Ok(None);
        };
        // SAFETY: prepare runs before runtime threads exist.
        unsafe { std::env::remove_var("NEOMACS_DAEMON_READY_EVENT") };
        let name = raw
            .to_str()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| "invalid daemon readiness event name".to_string())?;
        let mut wide_name: Vec<u16> = name.encode_utf16().collect();
        wide_name.push(0);
        // SAFETY: wide_name is NUL-terminated and remains live for this call.
        let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, wide_name.as_ptr()) };
        if event.is_null() {
            return Err(format!(
                "cannot open daemon readiness event: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: OpenEventW returned an owned event handle on success.
        let mut event =
            Some(unsafe { OwnedHandle::from_raw_handle(event as *mut std::ffi::c_void) });
        return Ok(Some(Box::new(move || {
            let handle = event
                .take()
                .ok_or_else(|| "daemon readiness already signaled".to_string())?;
            // SAFETY: handle is a live event handle returned by OpenEventW.
            if unsafe { SetEvent(handle.as_raw_handle()) } == 0 {
                return Err(format!(
                    "I/O error during daemon initialization: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(())
        })));
    }

    let executable = std::env::current_exe()
        .map_err(|error| format!("cannot locate current executable: {error}"))?;
    let args = restart_args(&std::env::args_os().collect::<Vec<_>>());
    let event_name = unique_event_name();
    let mut wide_name: Vec<u16> = event_name.encode_utf16().collect();
    wide_name.push(0);
    // SAFETY: CreateEventW is process-global and wide_name remains live.
    let event = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, wide_name.as_ptr()) };
    if event.is_null() {
        return Err(format!(
            "cannot create daemon readiness event: {}",
            std::io::Error::last_os_error()
        ));
    }

    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut child_command = Command::new(&executable);
    child_command
        .args(args)
        .env("NEOMACS_DAEMON_READY_EVENT", &event_name)
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = match child_command.spawn() {
        Ok(child) => child,
        Err(error) => {
            // SAFETY: event came from CreateEventW.
            unsafe {
                let _ = CloseHandle(event);
            }
            return Err(format!("cannot launch daemon child: {error}"));
        }
    };

    let handles = [event, child.as_raw_handle()];
    // SAFETY: all handles are live and the wait owns no handle lifetime.
    let wait = unsafe {
        WaitForMultipleObjects(
            handles.len() as u32,
            handles.as_ptr(),
            0,
            DAEMON_STARTUP_TIMEOUT.as_millis() as u32,
        )
    };
    // SAFETY: event remains owned until this call.
    unsafe {
        let _ = CloseHandle(event);
    }

    match wait {
        WAIT_OBJECT_0 => std::process::exit(0),
        result if result == WAIT_OBJECT_0 + 1 => {
            let detail = match child.wait() {
                Ok(status) => status
                    .code()
                    .map(|code| format!("exit code {code}"))
                    .unwrap_or_else(|| "terminated by signal".to_string()),
                Err(error) => format!("status unavailable: {error}"),
            };
            terminate_windows_child(&mut child);
            Err(format!("daemon child exited before readiness ({detail})"))
        }
        WAIT_TIMEOUT => {
            terminate_windows_child(&mut child);
            Err("timed out after 30 seconds waiting for daemon readiness".to_string())
        }
        WAIT_FAILED => {
            let error = std::io::Error::last_os_error();
            terminate_windows_child(&mut child);
            Err(format!("daemon readiness wait failed: {error}"))
        }
        _ => {
            terminate_windows_child(&mut child);
            Err(format!(
                "daemon readiness wait returned unexpected result {wait:#x}"
            ))
        }
    }
}

#[cfg(windows)]
fn unique_event_name() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static EVENT_COUNTER: AtomicU64 = AtomicU64::new(0);
    let sequence = EVENT_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(r"Local\neomacs-daemon-{}-{sequence}", std::process::id())
}

#[cfg(windows)]
fn terminate_windows_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// # Safety
/// Matches the Unix single-threaded startup contract.
#[cfg(not(any(unix, windows)))]
pub(super) unsafe fn prepare(options: Option<&Options>) -> Result<Option<DaemonNotifier>, String> {
    if options.is_some() {
        Err("daemon mode is not supported on this platform".into())
    } else {
        Ok(None)
    }
}

/// Re-exec a daemon in place, retaining its foreground/background identity.
/// A background daemon is already detached: do not fork a second time.
pub(super) fn restart(args: &[OsString]) -> ! {
    let executable = std::env::current_exe().unwrap_or_else(|error| {
        eprintln!("neomacs: cannot restart: {error}");
        std::process::exit(1);
    });
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new(executable);
        if let Some(arg0) = args.first() {
            command.arg0(arg0);
        }
        command.args(restart_args(args));
        let error = command.exec();
        eprintln!("neomacs: cannot restart: {error}");
    }
    #[cfg(windows)]
    {
        use std::process::Stdio;
        let status = std::process::Command::new(executable)
            .args(restart_args(args))
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status();
        match status {
            Ok(status) => std::process::exit(status.code().unwrap_or(1)),
            Err(error) => eprintln!("neomacs: cannot restart: {error}"),
        }
    }
    std::process::exit(1);
}

#[cfg(test)]
#[path = "daemon/tests/daemon_test.rs"]
mod tests;
