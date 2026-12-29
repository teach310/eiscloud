//! 1つのデータのフォルダを、同時に使うプロセスは1つ。

use std::fs::{File, TryLockError};
use std::io;
use std::path::Path;

/// 捨てるか、プロセスが終わる（落ちる）と外れる
#[derive(Debug)]
pub struct Lock(#[allow(dead_code, reason = "開いている間だけ効く")] File);

/// データのフォルダの鍵を取る。ほかが持っていれば None。フォルダがなければエラー（作らない）。
/// [`crate::setup`] は自分で取る。[`crate::run`] は取らないので、呼ぶ側が、回している間持つ。
///
/// 鍵はフォルダそのものにかける。中にファイルを作らないので、消されて2つ目が取れることも、
/// 違うフォルダに何かを残すこともない
pub fn lock(data: &Path) -> io::Result<Option<Lock>> {
    let file = File::open(data)?;
    if !file.metadata()?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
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
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "中に何も作らない");
        drop(first);
        assert!(lock(&dir).unwrap().is_some());
        let file = dir.join("file");
        std::fs::write(&file, b"").unwrap();
        assert_eq!(lock(&file).unwrap_err().kind(), io::ErrorKind::NotADirectory);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
