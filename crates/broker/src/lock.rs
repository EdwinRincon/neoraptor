//! The host lock: at most one broker on this machine.

use crate::StartError;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;

/// Held until it is dropped. The kernel also releases it when the process ends, and never
/// after a time, so a paused broker is not replaced.
#[derive(Debug)]
pub(crate) struct HostLock(File);

impl HostLock {
    pub(crate) fn acquire(path: &Path) -> Result<Self, StartError> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(StartError::LockFile)?;
        match file.try_lock() {
            Ok(()) => Ok(Self(file)),
            Err(TryLockError::WouldBlock) => Err(StartError::AlreadyRunning),
            Err(TryLockError::Error(error)) => Err(StartError::LockFile(error)),
        }
    }
}

impl Drop for HostLock {
    /// Closing the file is not enough: a child process that is just being started shares it
    /// for a moment. If this fails, the lock ends with the last copy of the file.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
