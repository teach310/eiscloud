//! 試験で触ってよい場所。`~/eisdrive-trial` の外には書かない。

use std::path::PathBuf;

/// `~/eisdrive-trial`
pub fn root() -> PathBuf {
    let home = std::env::var_os("HOME").expect("HOME がない");
    PathBuf::from(home).join("eisdrive-trial")
}

/// 見張るフォルダ
pub fn watched() -> PathBuf {
    root().join("watched")
}

/// 見張りの外。ここから入れる、ここへ出す試験に使う
pub fn outside() -> PathBuf {
    root().join("outside")
}

/// アプリの記録
pub fn state() -> PathBuf {
    root().join("state")
}

/// 試験用のフォルダは `scripts/` が作る。ないときに勝手に作らない
pub fn ready() -> std::io::Result<()> {
    if !root().is_dir() {
        return Err(std::io::Error::other("~/eisdrive-trial がない"));
    }
    for dir in [watched(), outside(), state()] {
        std::fs::create_dir_all(dir)?;
    }
    Ok(())
}
