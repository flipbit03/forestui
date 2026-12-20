//! Being told the moment a process exits — any process, not only a child.
//!
//! A Claude that crashes or is `kill -9`ed skips every hook, so nothing on
//! disk changes when it dies; only the process itself can say it is gone.
//! The kernel can say so as an event: a `pidfd` (Linux 5.3+) becomes
//! readable when its process exits, and a kqueue holding an `EVFILT_PROC` /
//! `NOTE_EXIT` filter (macOS) does the same. Either descriptor is awaited
//! through tokio's reactor, so a watch costs no thread and no timer.
//!
//! Where neither exists — another platform, an old kernel, a sandbox that
//! forbids the call — [`watch`] says [`Unavailable`] and the caller falls
//! back to re-checking on a clock.

use std::os::fd::{FromRawFd, OwnedFd};

/// Why exits cannot be watched here. Said once by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable(pub String);

/// What a watch on one pid turned out to be.
pub enum Watch {
    /// A descriptor that becomes readable when the process exits.
    Pending(OwnedFd),
    /// The process was already gone when the watch was asked for.
    Exited,
}

/// Start watching `pid` for its exit.
pub fn watch(pid: u32) -> Result<Watch, Unavailable> {
    platform_watch(pid)
}

#[cfg(target_os = "linux")]
fn platform_watch(pid: u32) -> Result<Watch, Unavailable> {
    let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
        return Err(Unavailable(format!("pid {pid} out of range")));
    };
    // SAFETY: `pidfd_open(pid, 0)` takes no pointers; on success it returns
    // a fresh descriptor this process owns, handed straight to `OwnedFd`.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, raw_pid, 0) };
    if fd < 0 {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ESRCH) => Ok(Watch::Exited),
            _ => Err(Unavailable(format!("pidfd_open: {error}"))),
        };
    }
    let Ok(fd) = i32::try_from(fd) else {
        return Err(Unavailable(
            "pidfd_open returned an invalid descriptor".into(),
        ));
    };
    // SAFETY: `fd` was just returned by the kernel and nothing else owns it.
    Ok(Watch::Pending(unsafe { OwnedFd::from_raw_fd(fd) }))
}

#[cfg(target_os = "macos")]
fn platform_watch(pid: u32) -> Result<Watch, Unavailable> {
    // SAFETY: `kqueue()` takes no arguments and returns a descriptor we own.
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        return Err(Unavailable(format!(
            "kqueue: {}",
            std::io::Error::last_os_error()
        )));
    }
    // SAFETY: `kq` was just returned by the kernel and nothing else owns it.
    let owned = unsafe { OwnedFd::from_raw_fd(kq) };
    let change = libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: one valid change record in, no event buffer out, no timeout.
    let result = unsafe { libc::kevent(kq, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
    if result < 0 {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ESRCH) => Ok(Watch::Exited),
            _ => Err(Unavailable(format!("kevent: {error}"))),
        };
    }
    Ok(Watch::Pending(owned))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn platform_watch(_pid: u32) -> Result<Watch, Unavailable> {
    Err(Unavailable("not supported on this platform".into()))
}

/// Resolve when the watched process has exited. An error from the reactor
/// resolves too: the caller then re-checks, which is the safe direction.
pub async fn exited(fd: OwnedFd) {
    if let Ok(fd) = tokio::io::unix::AsyncFd::with_interest(fd, tokio::io::Interest::READABLE) {
        let _ = fd.readable().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A child that exits is reported as exited, and a pid that is already
    /// gone is reported at once.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn an_exit_is_an_event() {
        let mut child = std::process::Command::new("sleep")
            .arg("0.2")
            .spawn()
            .expect("sleep runs");
        let pid = child.id();
        let fd = match watch(pid) {
            Ok(Watch::Pending(fd)) => fd,
            Ok(Watch::Exited) => panic!("the child is still running"),
            // A sandbox may forbid the call; that is the fallback's case.
            Err(Unavailable(reason)) => {
                eprintln!("exit watches unavailable here: {reason}");
                let _ = child.wait();
                return;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), exited(fd))
            .await
            .expect("the exit was reported");
        let _ = child.wait();
        // Reaped: the pid no longer exists.
        assert!(matches!(watch(pid), Ok(Watch::Exited) | Err(_)));
    }
}
