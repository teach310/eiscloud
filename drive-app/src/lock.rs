//! 1つのデータのフォルダを、同時に使うプロセスは1つ。

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

/// 捨てるか、プロセスが終わる（落ちる）と外れる
#[derive(Debug)]
pub struct Lock(#[allow(dead_code, reason = "開いている間だけ効く")] File);

/// データのフォルダの鍵を取る。ほかが持っていれば None。フォルダがなければエラー（作らない）。
/// [`crate::setup`] は自分で取る。[`crate::run`] は取らないので、呼ぶ側が、回している間持つ
pub fn lock(data: &Path) -> io::Result<Option<Lock>> {
    let file = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(data.join("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Lock(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 持てるのは1つだけで_捨てると外れる() {
        let dir = std::env::temp_dir().join(format!("eisdrive-app-lock-{}", std::process::id()));
        assert_eq!(lock(&dir).unwrap_err().kind(), io::ErrorKind::NotFound);
        std::fs::create_dir(&dir).unwrap();
        let first = lock(&dir).unwrap().unwrap();
        assert!(lock(&dir).unwrap().is_none());
        drop(first);
        assert!(lock(&dir).unwrap().is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
