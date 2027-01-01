//! 本人が止めたかを、データのフォルダのファイル1つで持つ。あれば停止中。
//! 止めたまま終了しても、次に開いたときも止まったままにする。

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

const FILE: &str = "paused";

/// ないと分かるときだけ、止めていない。読めなければ、止めている側にする
pub fn is_paused(data: &Path) -> bool {
    !matches!(fs::symlink_metadata(data.join(FILE)), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// ディスクへ書き切る（消し切る）。戻り値は、変えたあとの実際の様子。
/// 失敗しても、ファイルのあるなしに合わせるので、開き直したときと食い違わない
pub fn set_paused(data: &Path, paused: bool) -> bool {
    // 結果は、下でファイルを見て決める
    let _ = if paused { create(data) } else { remove(data) };
    is_paused(data)
}

fn create(data: &Path) -> io::Result<()> {
    match OpenOptions::new().write(true).create_new(true).mode(0o600).open(data.join(FILE)) {
        Ok(file) => file.sync_all()?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    File::open(data)?.sync_all()
}

fn remove(data: &Path) -> io::Result<()> {
    match fs::remove_file(data.join(FILE)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    File::open(data)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 書いて消す_できないときは実際の様子を返す() {
        let dir = std::env::temp_dir().join(format!("eisdrive-app-pause-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // フォルダがなければ書けない。ないと分かるので、止めていない
        assert!(!is_paused(&dir));
        assert!(!set_paused(&dir, true));
        fs::create_dir(&dir).unwrap();
        for _ in 0..2 {
            assert!(set_paused(&dir, true));
            assert!(is_paused(&dir));
        }
        for _ in 0..2 {
            assert!(!set_paused(&dir, false));
        }
        // 消せないもの（ここではフォルダ）があれば、止めたまま
        fs::create_dir(dir.join(FILE)).unwrap();
        assert!(set_paused(&dir, false));
        // 読めなければ、止めている側
        let file = dir.join("file");
        fs::write(&file, b"").unwrap();
        assert!(is_paused(&file));
        assert!(set_paused(&file, false));
        fs::remove_dir_all(&dir).unwrap();
    }
}
