//! 設定の窓で入れた文字。日本語が正しく届いたかを、あとからファイルで確認できるようにする。

use std::io;

use crate::place;

pub fn save(name: &str, memo: &str) -> io::Result<()> {
    std::fs::create_dir_all(place::state())?;
    std::fs::write(place::state().join("settings.txt"), format!("{name}\n{memo}\n"))
}

pub fn load() -> (String, String) {
    let text = std::fs::read_to_string(place::state().join("settings.txt")).unwrap_or_default();
    let mut lines = text.lines().map(String::from);
    (lines.next().unwrap_or_default(), lines.next().unwrap_or_default())
}
