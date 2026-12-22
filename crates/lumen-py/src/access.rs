//! What the platform lets scripts reach, for natives that cannot say it with `needs(..)`: the
//! need depends on the arguments, or a descriptor comes in or goes out by its number.

use crate::object::{Obj, R};
use crate::platform::{Caps, Files};
use crate::vm::Interp;
use lumen_bind::NativeError;

impl Interp {
    pub fn allows(&self, needs: Caps) -> bool {
        self.access.caps().contains(needs)
    }

    /// Fails as a native declared with these `needs(..)` does.
    pub fn require(&mut self, needs: Caps) -> R<()> {
        if self.allows(needs) {
            return Ok(());
        }
        Err(crate::bind::native_error(self, NativeError::denied(needs)))
    }

    pub fn files(&self) -> Files {
        Files::new(self.platform.borrow().filesystem())
    }

    /// Whether scripts see the process's own file system, so its working directory is theirs.
    pub fn sees_host_files(&self) -> bool {
        self.access.files().is_host()
    }

    /// The operating system's descriptor for `fd`. `EBADF` when scripts do not own it, so a
    /// number can never name something the host has open.
    pub fn os_fd(&mut self, fd: i32) -> R<i32> {
        let found = self.files().os_fd(fd);
        found.ok_or_else(|| self.code_error("EBADF"))
    }

    /// The operating system's descriptor to wait on for `fd`: one that scripts own, or a
    /// standard stream.
    pub fn pollable(&self, fd: i32) -> Option<i32> {
        if lumen_os::fs::is_std(fd) {
            return Some(fd);
        }
        self.files().os_fd(fd)
    }

    /// Like [`Interp::os_fd`], but also the standard streams.
    pub fn stream_fd(&mut self, fd: i32) -> R<i32> {
        let found = self.pollable(fd);
        found.ok_or_else(|| self.code_error("EBADF"))
    }

    /// Gives scripts `fd`, which a native just opened. It must be closed through the file system.
    pub fn adopt(&mut self, fd: i32) -> R<i32> {
        if self.files().adopt(fd) {
            return Ok(fd);
        }
        let _ = lumen_os::fs::close(fd);
        Err(self.code_error("ENOSYS"))
    }

    /// For calls on files the platform's file system does not have: the error that makes the
    /// standard library go on without them.
    pub fn optional_file_call(&mut self) -> R<()> {
        if self.allows(Caps::DISK) {
            return Ok(());
        }
        Err(self.code_error("ENOTSUP"))
    }

    pub fn code_error(&mut self, code: &'static str) -> Obj {
        self.os_error_errno(lumen_os::FsError(code).errno(), None, None)
    }
}
