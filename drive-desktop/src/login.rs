//! 「ログイン時に開く」。本人の LaunchAgent の plist を、置く・消すだけで、`launchctl` は呼ばない。
//! 効くのは次のログインから。決まりは docs/eisdrive.md の「アプリ（Mac）」。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

/// launchd の名前。`.app` のバンドル ID と同じ
pub const LABEL: &str = "local.eisdrive";

/// `exe` が `<名前>.app/Contents/MacOS/` の中にあれば、そのまま返す
pub fn bundled(exe: PathBuf) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    (macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" && app.extension()? == "app").then_some(exe)
}

pub struct Login {
    agents: PathBuf,
    text: String,
}

impl Login {
    /// `exe` の道が XML に書けなければ None
    pub fn new(home: &Path, exe: &Path) -> Option<Login> {
        let exe = exe.to_str()?;
        if exe.chars().any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}')) {
            return None;
        }
        let exe = exe.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let text = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{exe}</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>AssociatedBundleIdentifiers</key>
	<string>{LABEL}</string>
</dict>
</plist>
"#
        );
        Some(Login { agents: home.join("Library/LaunchAgents"), text })
    }

    fn plist(&self) -> PathBuf {
        self.agents.join(format!("{LABEL}.plist"))
    }

    /// plist があり、中身がいまの道で作るものと同じ。`.app` を動かしたあとは、切になる
    pub fn is_on(&self) -> bool {
        let plist = self.plist();
        // パイプなどを開いて、止まらないようにする
        plist.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() == self.text.len() as u64)
            && fs::read(plist).is_ok_and(|read| read == self.text.as_bytes())
    }

    /// 触るのは、自分の名前のファイルだけ。エラーを返したときは、plist の有り無しも中身も変わっていない
    pub fn set(&self, on: bool) -> io::Result<()> {
        if !on {
            return match fs::remove_file(self.plist()) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        fs::create_dir_all(&self.agents)?;
        // 終わりが .plist でない名前に書き切ってから、付け替える。書きかけは、launchd が読まない
        let new = self.agents.join(format!("{LABEL}.plist.new"));
        // 前に途中で落ちた残り
        let _ = fs::remove_file(&new);
        let written = (|| {
            let mut file = OpenOptions::new().write(true).create_new(true).mode(0o644).open(&new)?;
            file.write_all(self.text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&new, self.plist())
        })();
        match &written {
            // もう置けているので、ここで失敗しても、失敗にしない
            Ok(()) => drop(File::open(&self.agents).and_then(|dir| dir.sync_all())),
            Err(_) => drop(fs::remove_file(&new)),
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let dir = std::env::temp_dir().join(format!("eisdrive-login-{name}-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Dir(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn 入れると外すは_自分のファイルだけ() {
        let home = Dir::new("set");
        let login = Login::new(&home.0, Path::new("/a/x.app/Contents/MacOS/eisdrive")).unwrap();
        let agents = home.0.join("Library/LaunchAgents");
        assert!(!login.is_on());
        // ないものを外しても、失敗にしない
        login.set(false).unwrap();
        login.set(true).unwrap();
        assert!(login.is_on());
        fs::write(agents.join("other.plist"), "x").unwrap();
        fs::write(agents.join("local.eisdrive.plist.new"), "前の残り").unwrap();
        login.set(true).unwrap();
        assert_eq!(names(&agents), ["local.eisdrive.plist", "other.plist"]);
        // 動かしたあとは切で、入れ直すと新しい道になる
        let moved = Login::new(&home.0, Path::new("/b/x.app/Contents/MacOS/eisdrive")).unwrap();
        assert!(!moved.is_on());
        moved.set(true).unwrap();
        assert!(moved.is_on() && !login.is_on());
        moved.set(false).unwrap();
        assert_eq!(names(&agents), ["other.plist"]);
    }

    #[test]
    fn 書けなければ_切のまま() {
        let home = Dir::new("fail");
        // LaunchAgents の場所がファイル
        fs::create_dir(home.0.join("Library")).unwrap();
        fs::write(home.0.join("Library/LaunchAgents"), "x").unwrap();
        let login = Login::new(&home.0, Path::new("/x.app/Contents/MacOS/eisdrive")).unwrap();
        assert!(login.set(true).is_err());
        assert!(!login.is_on());
    }

    #[test]
    fn 付け替えたあとの失敗は_失敗にしない() {
        let home = Dir::new("sync");
        let login = Login::new(&home.0, Path::new("/x.app/Contents/MacOS/eisdrive")).unwrap();
        let agents = home.0.join("Library/LaunchAgents");
        fs::create_dir_all(&agents).unwrap();
        // 書けるが開けないので、付け替えはできて、フォルダの同期だけが失敗する（root では、失敗しない）
        fs::set_permissions(&agents, fs::Permissions::from_mode(0o300)).unwrap();
        let written = login.set(true);
        let on = login.is_on();
        fs::set_permissions(&agents, fs::Permissions::from_mode(0o700)).unwrap();
        written.unwrap();
        assert!(on);
    }

    #[test]
    fn システム設定で_app_と結びつける() {
        let login = Login::new(Path::new("/h"), Path::new("/x.app/Contents/MacOS/eisdrive")).unwrap();
        assert!(login.text.contains("<key>AssociatedBundleIdentifiers</key>\n\t<string>local.eisdrive</string>"));
    }

    #[test]
    fn 道は_xml_に書ける形にする() {
        let login = Login::new(Path::new("/h"), Path::new("/a&b/<c>.app/Contents/MacOS/eisdrive")).unwrap();
        assert!(login.text.contains("<string>/a&amp;b/&lt;c&gt;.app/Contents/MacOS/eisdrive</string>"));
        assert!(Login::new(Path::new("/h"), Path::new("/a\nb")).is_none());
    }

    #[test]
    fn app_の中の実行ファイルだけ() {
        assert!(bundled("/a/eisdrive.app/Contents/MacOS/eisdrive".into()).is_some());
        for path in ["/a/target/release/eisdrive", "/a/MacOS/eisdrive", "/a/x/Contents/MacOS/eisdrive", "eisdrive"] {
            assert!(bundled(path.into()).is_none(), "{path}");
        }
    }
}
