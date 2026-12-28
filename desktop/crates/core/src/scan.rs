//! フォルダの中身の控えと、前の控えとの比べ。止まっていた間の変化は、これで見つける。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub dir: bool,
    pub len: u64,
    pub modified: u128,
    /// ファイルの番号。名前が変わっても同じ
    pub id: u64,
}

pub type Snapshot = BTreeMap<String, Entry>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    Added(String),
    Changed(String),
    Moved { from: String, to: String },
    Removed(String),
}

#[cfg(unix)]
fn file_id(meta: &fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::ino(meta)
}

#[cfg(not(unix))]
fn file_id(_: &fs::Metadata) -> u64 {
    0
}

pub fn scan(root: &Path) -> io::Result<Snapshot> {
    let mut found = Snapshot::new();
    let mut waiting = vec![root.to_path_buf()];
    while let Some(dir) = waiting.pop() {
        for item in fs::read_dir(&dir)? {
            let item = item?;
            // 見ている間に消えることがある
            let Ok(meta) = item.metadata() else { continue };
            let path = item.path();
            let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
            let name = path.strip_prefix(root).unwrap_or(&path);
            found.insert(
                name.to_string_lossy().into_owned(),
                Entry { dir: meta.is_dir(), len: if meta.is_dir() { 0 } else { meta.len() }, modified, id: file_id(&meta) },
            );
            if meta.is_dir() {
                waiting.push(path);
            }
        }
    }
    Ok(found)
}

pub fn diff(old: &Snapshot, new: &Snapshot) -> Vec<Change> {
    let gone: HashMap<u64, &String> =
        old.iter().filter(|(name, e)| e.id != 0 && !new.contains_key(*name)).map(|(name, e)| (e.id, name)).collect();
    let mut moved_from = Vec::new();
    let mut changes = Vec::new();
    for (name, now) in new {
        match old.get(name) {
            // フォルダの更新時刻は、中身の増減で変わるだけなので見ない
            Some(before) if before.dir && now.dir => {}
            Some(before) if before == now => {}
            Some(_) => changes.push(Change::Changed(name.clone())),
            None => match gone.get(&now.id) {
                Some(from) if old[*from].dir == now.dir => {
                    moved_from.push((*from).clone());
                    changes.push(Change::Moved { from: (*from).clone(), to: name.clone() });
                    if !now.dir && (old[*from].len, old[*from].modified) != (now.len, now.modified) {
                        changes.push(Change::Changed(name.clone()));
                    }
                }
                _ => changes.push(Change::Added(name.clone())),
            },
        }
    }
    for name in old.keys() {
        if !new.contains_key(name) && !moved_from.contains(name) {
            changes.push(Change::Removed(name.clone()));
        }
    }
    changes.sort();
    changes
}

/// 1行に1件。名前に改行やタブが入ることがあるので `escape_default` で書く
pub fn write(snapshot: &Snapshot) -> String {
    let mut text = String::new();
    for (name, e) in snapshot {
        text.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", u8::from(e.dir), e.len, e.modified, e.id, encode(name)));
    }
    text
}

pub fn read(text: &str) -> Option<Snapshot> {
    text.lines()
        .map(|line| {
            let mut parts = line.splitn(5, '\t');
            let dir = parts.next()? == "1";
            let len = parts.next()?.parse().ok()?;
            let modified = parts.next()?.parse().ok()?;
            let id = parts.next()?.parse().ok()?;
            Some((decode(parts.next()?)?, Entry { dir, len, modified, id }))
        })
        .collect()
}

fn encode(name: &str) -> String {
    name.replace('%', "%25").replace('\n', "%0A").replace('\r', "%0D").replace('\t', "%09")
}

fn decode(text: &str) -> Option<String> {
    let mut parts = text.split('%');
    let mut name = parts.next()?.to_string();
    for part in parts {
        name.push(match part.get(..2)? {
            "25" => '%',
            "0A" => '\n',
            "0D" => '\r',
            "09" => '\t',
            _ => return None,
        });
        name.push_str(&part[2..]);
    }
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(id: u64, len: u64, modified: u128) -> Entry {
        Entry { dir: false, len, modified, id }
    }

    fn folder(id: u64) -> Entry {
        Entry { dir: true, len: 0, modified: 0, id }
    }

    fn snapshot(items: &[(&str, Entry)]) -> Snapshot {
        items.iter().map(|(n, e)| (n.to_string(), e.clone())).collect()
    }

    #[test]
    fn 増えた_直した_消えた_動いたを見分ける() {
        let old = snapshot(&[("a", file(1, 1, 1)), ("b", file(2, 1, 1)), ("c", file(3, 1, 1)), ("d", file(4, 1, 1))]);
        let new = snapshot(&[("a", file(1, 1, 1)), ("b", file(2, 5, 9)), ("e", file(3, 1, 1)), ("f", file(5, 1, 1))]);
        assert_eq!(
            diff(&old, &new),
            vec![
                Change::Added("f".into()),
                Change::Changed("b".into()),
                Change::Moved { from: "c".into(), to: "e".into() },
                Change::Removed("d".into()),
            ]
        );
    }

    #[test]
    fn フォルダごと動かすと中身も動いたと分かる() {
        let old = snapshot(&[("x", folder(1)), ("x/a", file(2, 1, 1))]);
        let new = snapshot(&[("y", folder(1)), ("y/a", file(2, 1, 1))]);
        assert_eq!(
            diff(&old, &new),
            vec![Change::Moved { from: "x".into(), to: "y".into() }, Change::Moved { from: "x/a".into(), to: "y/a".into() },]
        );
    }

    #[test]
    fn 別名で書いて置き換えた保存は直したとみなす() {
        let old = snapshot(&[("a", file(1, 1, 1))]);
        let new = snapshot(&[("a", file(9, 1, 2))]);
        assert_eq!(diff(&old, &new), vec![Change::Changed("a".into())]);
    }

    #[test]
    fn 動かして直したものは両方出す() {
        let old = snapshot(&[("a", file(1, 1, 1))]);
        let new = snapshot(&[("b", file(1, 2, 2))]);
        assert_eq!(diff(&old, &new), vec![Change::Changed("b".into()), Change::Moved { from: "a".into(), to: "b".into() }]);
    }

    #[test]
    fn 控えは書いて読んでも同じ() {
        let s = snapshot(&[("100%\n\t名前", file(1, 2, 3)), ("か\u{3099}", folder(4)), ("が", file(5, 6, 7))]);
        assert_eq!(read(&write(&s)), Some(s));
        assert_eq!(read("壊れた行"), None);
    }
}
