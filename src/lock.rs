//! `flock(2)`-based exclusive lock on `<data>/lock`.

use std::fs::{self, File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::Path;

use anyhow::{bail, Context, Result};

pub struct FileLock {
    file: File,
}

impl FileLock {
    /// Try to take an exclusive non-blocking lock. Fails with a clear message
    /// when another apkpm process holds it.
    pub fn acquire(path: &Path) -> Result<FileLock> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create dir {}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("open lock file {}", path.display()))?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                bail!(
                    "another apkpm process is running (lock {} is held)",
                    path.display()
                );
            }
            return Err(err).with_context(|| format!("flock {}", path.display()));
        }
        Ok(FileLock { file })
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_lock_blocks_second_holder_and_releases() {
        let dir = std::env::temp_dir().join(format!(
            "apkpm-lock-test-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        let path = dir.join("lock");
        let first = FileLock::acquire(&path).unwrap();
        let second = FileLock::acquire(&path);
        assert!(second.is_err());
        let msg = format!("{:#}", second.err().unwrap());
        assert!(msg.contains("another apkpm process"), "{msg}");
        drop(first);
        let third = FileLock::acquire(&path).unwrap();
        drop(third);
        let _ = fs::remove_dir_all(&dir);
    }
}
