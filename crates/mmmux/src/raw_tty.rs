//! Minimal RAII raw-terminal guard for `mm attach`.

pub const DETACH_KEY: u8 = 0x1c;

#[cfg(unix)]
use std::os::unix::io::RawFd;

#[cfg(unix)]
pub struct RawTtyGuard {
    fd: RawFd,
    saved: libc::termios,
    restored: bool,
}

#[cfg(unix)]
impl RawTtyGuard {
    pub fn enter(fd: RawFd) -> Result<Option<Self>, String> {
        // SAFETY: `isatty` is safe for any file descriptor.
        if unsafe { libc::isatty(fd) } == 0 {
            return Ok(None);
        }
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is confirmed to be a TTY; `saved` is valid writable storage.
        if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
            return Err(format!(
                "tcgetattr failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut raw = saved;
        // SAFETY: `raw` is an initialized `termios` struct.
        unsafe { libc::cfmakeraw(&mut raw) };
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        // SAFETY: `fd` is a TTY and `raw` is a valid `termios` struct.
        if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &raw) } != 0 {
            return Err(format!(
                "tcsetattr(raw) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Some(Self {
            fd,
            saved,
            restored: false,
        }))
    }

    /// Restore the saved terminal attributes, retrying `EINTR` and propagating OS errors.
    pub fn restore_with_result(&mut self) -> Result<(), String> {
        if self.restored {
            return Ok(());
        }
        loop {
            // SAFETY: `self.saved` was captured from `tcgetattr(self.fd)` when entering raw mode.
            let rc = unsafe { libc::tcsetattr(self.fd, libc::TCSAFLUSH, &self.saved) };
            if rc == 0 {
                self.restored = true;
                return Ok(());
            }
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("tcsetattr(restore) failed: {err}"));
        }
    }

    pub fn restore(&mut self) {
        let _ = self.restore_with_result();
    }
}

#[cfg(unix)]
impl Drop for RawTtyGuard {
    fn drop(&mut self) {
        let _ = self.restore_with_result();
    }
}
