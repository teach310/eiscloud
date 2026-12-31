//! 本人の操作。`drive-sync/tests/random.rs` と `drive-link/tests/random.rs` で、同じものを使う

use super::Rng;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const NAMES: &[&str] = &["a.txt", "A.txt", "b.txt", "か\u{3099}.txt", "が.txt", "c", "d:e", "CON", "写真", "写真 (2)"];
/// 全部消すとフォルダが止まるので、本人が触らないファイルを1つ置く
pub const KEEP: &str = "keep";

/// 大きいファイルの、番号のあとに足す長さ。部分（4MB）に分かれる大きさ
const PAD: usize = 4_300_000;

/// 大きいファイルの中身は番号にする。壊れていれば、そのまま返す（どの番号でもなくなる）
pub fn label(text: &str) -> &str {
    match text.split_once('\n') {
        Some((token, pad)) if pad.len() == PAD && pad.bytes().all(|b| b == b'x') => token,
        _ => text,
    }
}

/// 本人がしたこと
#[derive(Default)]
pub struct Book {
    pub rng: Rng,
    pub last: u64,
    /// 0 でなければ、この数に1回、部分に分かれる大きさで書く
    pub big: usize,
    /// 大きく書いた回数。試験が遅くならないように、上限がある
    pub bigs: usize,
    /// 本人が作った中身の全部
    pub made: Vec<String>,
    /// 直したあとの中身
    pub next: HashMap<String, Vec<String>>,
    /// 本人が消した中身
    pub dead: HashSet<String>,
    /// 本人が写したか、名前か場所を変えた中身。2つあってよい。
    /// ほかの端末の操作と重なると、両方の結果が残る。控えをなくしたときも、写しと区別できない
    pub twice: HashSet<String>,
    pub log: Vec<String>,
}

/// `.eisdrive` と `KEEP` を除いた、道と、フォルダか
pub fn entries(root: &Path) -> Vec<(PathBuf, bool)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, bool)>) {
        let mut found: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().collect();
        found.sort_by_key(|e| e.file_name());
        for entry in found {
            let name = entry.file_name();
            if name == ".eisdrive" || name == KEEP {
                continue;
            }
            let dir = entry.file_type().is_ok_and(|t| t.is_dir());
            out.push((entry.path(), dir));
            if dir {
                walk(&entry.path(), out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

impl Book {
    pub fn token(&mut self) -> String {
        self.last += 1;
        let text = format!("t{:08}", self.last);
        self.made.push(text.clone());
        text
    }
    /// 番号を、ファイルに書く中身にする
    fn content(&mut self, token: &str) -> String {
        if self.big > 0 && self.bigs < 3 && self.rng.one_in(self.big) {
            self.bigs += 1;
            format!("{token}\n{}", "x".repeat(PAD))
        } else {
            token.into()
        }
    }
    fn edited(&mut self, path: &Path, to: &str) {
        if let Ok(was) = fs::read_to_string(path) {
            self.next.entry(label(&was).into()).or_default().push(to.into());
        }
    }
    fn removed(&mut self, path: &Path) {
        if path.is_dir() {
            for (path, _) in entries(path) {
                self.removed_file(&path);
            }
        } else {
            self.removed_file(path);
        }
    }
    fn removed_file(&mut self, path: &Path) {
        if let Ok(text) = fs::read_to_string(path) {
            self.dead.insert(label(&text).into());
        }
    }
    /// ファイルを直す。書き方は、そのまま、時刻を変えずに、別名で書いて置き換える
    fn edit(&mut self, path: &Path) -> &'static str {
        let new = self.token();
        self.edited(path, &new);
        let new = self.content(&new);
        let changed = |path: &Path| fs::metadata(path).map(|m| (m.ctime(), m.ctime_nsec() / 1_000_000)).unwrap();
        let before = changed(path);
        let how = match self.rng.below(3) {
            0 => {
                fs::write(path, new).unwrap();
                "直す"
            }
            1 => {
                let mtime = fs::metadata(path).unwrap().modified().unwrap();
                let mut file = fs::OpenOptions::new().write(true).truncate(true).open(path).unwrap();
                file.write_all(new.as_bytes()).unwrap();
                file.set_modified(mtime).unwrap();
                "時刻を変えずに直す"
            }
            _ => {
                let temp = path.parent().unwrap().join(".swap");
                fs::write(&temp, new).unwrap();
                fs::rename(temp, path).unwrap();
                "別名で書いて置き換える"
            }
        };
        // 見直しの時計は先に進めてあるので、「控えた直前に変わったものは読む」が効かない。
        // ふつうの時計では起きない、同じミリ秒のうちの同じ大きさの書き直し（姿が変わらない）にしない
        while changed(path) == before {
            std::thread::sleep(std::time::Duration::from_millis(1));
            fs::set_permissions(path, fs::metadata(path).unwrap().permissions()).unwrap();
        }
        how
    }
    /// この道と、その中にあるものの中身を [`Book::twice`] に入れる
    fn moved(&mut self, path: &Path) {
        let inside = if path.is_dir() { entries(path) } else { vec![(path.to_path_buf(), false)] };
        for (file, _) in inside.into_iter().filter(|e| !e.1) {
            if let Ok(text) = fs::read_to_string(file) {
                self.twice.insert(label(&text).to_string());
            }
        }
    }
    /// 本人の操作を1つ。`roots` は、この端末のそろえるフォルダ
    pub fn user(&mut self, d: usize, roots: &[PathBuf]) {
        let root = roots[self.rng.below(roots.len())].clone();
        let all = entries(&root);
        let files: Vec<PathBuf> = all.iter().filter(|e| !e.1).map(|e| e.0.clone()).collect();
        let mut dirs: Vec<PathBuf> = all.iter().filter(|e| e.1).map(|e| e.0.clone()).collect();
        dirs.push(root.clone());
        let to = self.rng.pick(&dirs).unwrap().join(self.rng.pick(NAMES).unwrap());
        let free = !to.exists();
        let any = |rng: &mut Rng| rng.pick(&all).map(|e| e.0.clone());
        let log = match self.rng.below(20) {
            0..=4 if free => {
                let new = self.token();
                let content = self.content(&new);
                fs::write(&to, content).unwrap();
                format!("作る {to:?} {new}")
            }
            5 if free => {
                fs::create_dir(&to).unwrap();
                format!("フォルダ {to:?}")
            }
            6..=10 => {
                let Some(path) = self.rng.pick(&files).cloned() else { return };
                let how = self.edit(&path);
                format!("{how} {path:?}")
            }
            11..=13 => {
                let Some(from) = any(&mut self.rng) else { return };
                if !free || to.starts_with(&from) {
                    return;
                }
                self.moved(&from);
                fs::rename(&from, &to).unwrap();
                format!("動かす {from:?} → {to:?}")
            }
            14 => {
                let (Some(a), Some(b)) = (self.rng.pick(&files).cloned(), self.rng.pick(&files).cloned()) else { return };
                self.moved(&a);
                self.moved(&b);
                let temp = root.join(".swap");
                fs::rename(&a, &temp).unwrap();
                if a != b {
                    fs::rename(&b, &a).unwrap();
                }
                fs::rename(&temp, &b).unwrap();
                format!("入れ替える {a:?} {b:?}")
            }
            15 | 16 => {
                let Some(path) = any(&mut self.rng) else { return };
                self.removed(&path);
                if path.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) }.unwrap();
                format!("消す {path:?}")
            }
            17 if free => {
                let Some(from) = self.rng.pick(&files).cloned() else { return };
                fs::copy(&from, &to).unwrap();
                self.moved(&from);
                format!("写す {from:?} → {to:?}")
            }
            18 => {
                use std::os::unix::fs::PermissionsExt;
                let Some(path) = self.rng.pick(&files).cloned() else { return };
                let mode = fs::metadata(&path).unwrap().permissions().mode();
                fs::set_permissions(&path, fs::Permissions::from_mode(mode ^ 0o100)).unwrap();
                format!("実行の印 {path:?}")
            }
            // もう一方のフォルダへ
            19 if roots.len() > 1 => {
                let Some(from) = any(&mut self.rng) else { return };
                let other = roots.iter().find(|r| **r != root).unwrap();
                let to = other.join(from.file_name().unwrap());
                if to.exists() || from.file_name().unwrap() == ".eisdrive" {
                    return;
                }
                self.moved(&from);
                fs::rename(&from, &to).unwrap();
                format!("移す {from:?} → {to:?}")
            }
            _ => return,
        };
        self.log.push(format!("{d}: {log}"));
    }
    /// ディスクの呼び出しの直前に、その道を本人が触る
    pub fn meddle(&mut self, d: usize, call: &str, roots: &[PathBuf], path: &Path) {
        if !self.rng.one_in(25) || path.components().any(|c| c.as_os_str() == ".eisdrive") || path.ends_with(KEEP) {
            return;
        }
        let found: Vec<PathBuf> =
            roots.iter().map(|r| r.join(path)).filter(|p| p.parent().is_some_and(Path::is_dir) && !roots.contains(p)).collect();
        let Some(path) = self.rng.pick(&found).cloned() else { return };
        let log = if path.is_file() {
            match self.rng.below(4) {
                0 => {
                    self.removed(&path);
                    fs::remove_file(&path).unwrap();
                    "消す"
                }
                _ => self.edit(&path),
            }
        } else if !path.exists() {
            let new = self.token();
            let content = self.content(&new);
            fs::write(&path, content).unwrap();
            "作る"
        } else {
            return;
        };
        self.log.push(format!("{d}: （{call} の前に）{log} {path:?}"));
    }
    /// 直したあとのものまで、全部
    pub fn after(&self, text: &str) -> HashSet<String> {
        let mut out = HashSet::new();
        let mut left = vec![text.to_string()];
        while let Some(t) = left.pop() {
            if !out.contains(&t) {
                left.extend(self.next.get(&t).into_iter().flatten().cloned());
                out.insert(t);
            }
        }
        out
    }
}
