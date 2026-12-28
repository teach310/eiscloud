//! 控えの鍵の、ファイルへの置き方と、人との受け渡し。鍵を出すのは show だけで、端末の画面にしか出さない

use std::fs::{DirBuilder, File, OpenOptions, hard_link, remove_file};
use std::io::{self, BufRead, ErrorKind, IsTerminal, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rustix::termios::{LocalModes, OptionalActions, Termios, tcgetattr, tcsetattr};

use crate::backup::{Failed, Result};
use crate::seal::{BadKey, Key};

/// 鍵の文字は 69 文字。これより長いものは読まない
const LONGEST: u64 = 1000;

fn failed<T>(kind: &str) -> Result<T> {
    Err(Failed::new(kind))
}
fn trouble(e: &io::Error) -> Failed {
    Failed::new(&format!("key:{:?}", e.kind()))
}
fn parse(text: &str) -> Result<Key> {
    Key::parse(text).map_err(|e| Failed::new(if e == BadKey::Typo { "key_typo" } else { "key_shape" }))
}
/// まだない場所でも、あるところまでの本当の場所を調べる
fn real(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    for up in path.ancestors() {
        if let Ok(found) = up.canonicalize() {
            return Ok(path
                .strip_prefix(up)
                .map_or(found.clone(), |rest| if rest.as_os_str().is_empty() { found } else { found.join(rest) }));
        }
    }
    Ok(path)
}
/// 鍵を、データや控えと同じ場所に置かせない。一緒に写されたり、なくなったりするため
fn apart(path: &Path, others: &[&Path]) -> Result<()> {
    let place = real(path).map_err(|e| trouble(&e))?;
    for other in others {
        if place.starts_with(real(other).map_err(|e| trouble(&e))?) {
            return failed("key_place");
        }
    }
    Ok(())
}
fn read_text(from: impl Read) -> Result<String> {
    let mut text = String::new();
    match from.take(LONGEST).read_to_string(&mut text) {
        Err(e) if e.kind() == ErrorKind::InvalidData => failed("key_shape"),
        Err(e) => Err(trouble(&e)),
        Ok(_) => Ok(text),
    }
}

/// サーバーの機械に置いてある鍵。others は、鍵があってはいけない場所
pub fn read(path: Option<&Path>, others: &[&Path]) -> Result<Key> {
    let Some(path) = path else { return failed("no_key") };
    apart(path, others)?;
    let file = match File::open(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return failed("no_key"),
        opened => opened.map_err(|e| trouble(&e))?,
    };
    let meta = file.metadata().map_err(|e| trouble(&e))?;
    if !meta.is_file() {
        return failed("no_key");
    }
    if meta.mode() & 0o077 != 0 {
        return failed("key_permission");
    }
    parse(&read_text(file)?)
}
/// 人が持ってきたファイルの鍵。置き場所と権限は問わない
pub fn read_file(path: &Path) -> Result<Key> {
    parse(&read_text(File::open(path).map_err(|e| trouble(&e))?)?)
}

/// 新しい鍵を作って置く。書き切って、読み直せてから成功にする。もうあれば、何もせず key_exists
pub fn create(path: &Path, others: &[&Path]) -> Result<()> {
    apart(path, others)?;
    let path = &std::path::absolute(path).map_err(|e| trouble(&e))?;
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return failed("key_place") };
    if path.symlink_metadata().is_ok() {
        return failed("key_exists");
    }
    DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| trouble(&e))?;
    // 書きかけに、本当の名前を付けない
    let half = dir.join(format!("{}.part", name.to_string_lossy()));
    let text = format!("{}\n", Key::random().text());
    let mut named = false;
    let mut put = || -> io::Result<()> {
        match remove_file(&half) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&half)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        // すでにあるものを、上書きしない付け方
        hard_link(&half, path)?;
        named = true;
        remove_file(&half)?;
        File::open(dir)?.sync_all()?;
        if std::fs::read_to_string(path)? == text { Ok(()) } else { Err(ErrorKind::InvalidData.into()) }
    };
    put().map_err(|e| {
        let _ = remove_file(&half);
        if named {
            let _ = remove_file(path);
        }
        if e.kind() == ErrorKind::AlreadyExists { Failed::new("key_exists") } else { trouble(&e) }
    })
}

/// 端末の設定を変えている間。捨てると元に戻る
struct Quiet(Termios);
impl Quiet {
    /// 打った文字を画面に出さない。途中で止められて、設定や画面が戻らないことのないように、Ctrl-C も受けない
    fn new() -> io::Result<Quiet> {
        let old = tcgetattr(io::stdin())?;
        let mut new = old.clone();
        new.local_modes.remove(LocalModes::ECHO | LocalModes::ISIG);
        new.local_modes.insert(LocalModes::ICANON | LocalModes::ECHONL);
        tcsetattr(io::stdin(), OptionalActions::Flush, &new)?;
        Ok(Quiet(old))
    }
}
impl Drop for Quiet {
    fn drop(&mut self) {
        let _ = tcsetattr(io::stdin(), OptionalActions::Flush, &self.0);
    }
}
fn line() -> io::Result<String> {
    let mut out = Vec::new();
    io::stdin().lock().take(LONGEST).read_until(b'\n', &mut out)?;
    String::from_utf8(out).map_err(|_| ErrorKind::InvalidData.into())
}
/// 標準入力から受け取る。2つ目は、端末で人が打ったか
pub fn ask() -> Result<(Key, bool)> {
    if !io::stdin().is_terminal() {
        return Ok((parse(&read_text(io::stdin().lock())?)?, false));
    }
    let _quiet = Quiet::new().map_err(|e| trouble(&e))?;
    eprint!("保存してある鍵を入れて、Enter を押してください（画面には出ません。やめるときは、そのまま Enter）: ");
    match line() {
        Err(e) if e.kind() == ErrorKind::InvalidData => failed("key_shape"),
        Err(e) => Err(trouble(&e)),
        Ok(text) if text.trim().is_empty() => failed("cancelled"),
        Ok(text) => Ok((parse(&text)?, true)),
    }
}
/// 端末の、別の画面に出し、Enter を押したら消して元の画面に戻す
pub fn show(key: &Key) -> Result<()> {
    let mut out = io::stdout();
    if !out.is_terminal() || !io::stdin().is_terminal() {
        return failed("not_terminal");
    }
    struct Back;
    impl Drop for Back {
        fn drop(&mut self) {
            print!("\x1b[2J\x1b[H\x1b[?1049l");
            let _ = io::stdout().flush();
        }
    }
    let _quiet = Quiet::new().map_err(|e| trouble(&e))?;
    let _back = Back;
    write!(
        out,
        "\x1b[?1049h\x1b[2J\x1b[H控えの鍵\r\n\r\n{}\r\n\r\nパスワード管理アプリに写したら、Enter を押してください。この表示は消えます: ",
        key.text()
    )
    .and_then(|()| out.flush())
    .and_then(|()| line().map(drop))
    .map_err(|e| trouble(&e))
}
