#![cfg(target_os = "macos")]

mod common;

use common::Temp;
use eisdrive_mac::{Look, MOST_PLACES, Watch, jumped};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant, SystemTime};

const LIMIT: Duration = Duration::from_secs(20);

struct Seen {
    watch: Watch,
    woken: Receiver<()>,
}

impl Seen {
    fn start(root: &Path) -> Self {
        Self::every(root, Duration::from_secs(30))
    }

    fn every(root: &Path, every: Duration) -> Self {
        let (wake, woken) = channel();
        let watch = Watch::start_every(root, every, move || {
            let _ = wake.send(());
        })
        .unwrap();
        let seen = Self { watch, woken };
        // 始めた直後は、全部
        seen.woken.recv_timeout(LIMIT).unwrap();
        assert_eq!(seen.watch.take(), Some(Look::All));
        seen
    }

    /// `done` が true になるまで、合図を受け取る。期限を過ぎたら失敗
    fn until(&self, mut done: impl FnMut(&Look) -> bool) {
        let end = Instant::now() + LIMIT;
        loop {
            self.woken.recv_timeout(end.saturating_duration_since(Instant::now())).expect("no signal in time");
            let Some(look) = self.watch.take() else {
                continue;
            };
            if let Look::Under(places) = &look {
                assert!(places.len() <= MOST_PLACES);
            }
            if done(&look) {
                return;
            }
        }
    }

    /// 全部の場所が、何回かの合図のうちに入ること。`All` は数えない
    fn under(&self, wanted: &[&str]) {
        let mut left: BTreeSet<PathBuf> = wanted.iter().map(PathBuf::from).collect();
        self.until(|look| {
            if let Look::Under(places) = look {
                left.retain(|p| !places.contains(p));
            }
            left.is_empty()
        });
    }

    fn all(&self) {
        self.until(|look| *look == Look::All);
    }

    /// 張り直したあとの見張りが、`dir` の中の変化に気づくまで、書き直して待つ。
    /// 前の `All` が残っていることがあるので、1回の合図では確認できない
    fn alive(&self, root: &Path, dir: &str) {
        let end = Instant::now() + LIMIT;
        for n in 0.. {
            assert!(Instant::now() < end, "not watching");
            fs::write(root.join(dir).join("f"), n.to_string()).unwrap();
            if self.woken.recv_timeout(Duration::from_millis(500)).is_ok()
                && let Some(Look::Under(places)) = self.watch.take()
                && places.contains(Path::new(dir))
            {
                return;
            }
        }
    }
}

fn dirs(root: &Path, names: &[&str]) {
    for name in names {
        fs::create_dir_all(root.join(name)).unwrap();
    }
}

#[test]
fn each_change_names_its_place() {
    let temp = Temp::new();
    let (root, out) = (temp.path().join("root"), temp.path().join("out"));
    dirs(&out, &["come/deep"]);
    dirs(&root, &["make", "write", "remove", "rename", "from/moved/deep", "to", "leave/gone", "enter", "save"]);
    for file in ["write/f", "remove/f", "rename/f", "save/f"] {
        fs::write(root.join(file), "1").unwrap();
    }
    let seen = Seen::start(&root);

    fs::write(root.join("make/f"), "1").unwrap();
    seen.under(&["make"]);
    fs::write(root.join("write/f"), "22").unwrap();
    seen.under(&["write"]);
    fs::remove_file(root.join("remove/f")).unwrap();
    seen.under(&["remove"]);
    fs::rename(root.join("rename/f"), root.join("rename/g")).unwrap();
    seen.under(&["rename"]);
    // フォルダごと中で動かす
    fs::rename(root.join("from/moved"), root.join("to/moved")).unwrap();
    seen.under(&["from", "to", "to/moved"]);
    // 外へ出す
    fs::rename(root.join("leave/gone"), out.join("gone")).unwrap();
    seen.under(&["leave"]);
    // 外から入れる
    fs::rename(out.join("come"), root.join("enter/come")).unwrap();
    seen.under(&["enter", "enter/come"]);
    // 置き換えて保存する
    fs::write(root.join("save/.tmp"), "new").unwrap();
    fs::rename(root.join("save/.tmp"), root.join("save/f")).unwrap();
    seen.under(&["save"]);
    // 直下は、空の道。`.eisdrive/` の中も、そのまま
    fs::write(root.join("top"), "1").unwrap();
    seen.under(&[""]);
    dirs(&root, &[".eisdrive"]);
    seen.under(&["", ".eisdrive"]);
}

#[test]
fn spelling_of_the_given_path_does_not_matter() {
    let temp = Temp::new();
    // 作るのは「Sync」と「か＋濁点」、頼むのは大文字小文字と表し方の違う道
    for (made, asked) in [("Sync", "sYNC"), ("\u{304b}\u{3099}", "\u{304c}")] {
        dirs(temp.path(), &[&format!("{made}/in")]);
        if !temp.path().join(asked).exists() {
            continue; // 大文字小文字を区別するディスク
        }
        let seen = Seen::start(&temp.path().join(asked));
        fs::write(temp.path().join(made).join("in/f"), "1").unwrap();
        seen.under(&["in"]);
    }
}

#[test]
fn a_symlinked_prefix_is_resolved() {
    // TMPDIR は /var/… で、本当の道は /private/var/…
    let temp = Temp::new();
    let real = temp.path().join("real");
    dirs(&real, &["in"]);
    std::os::unix::fs::symlink(&real, temp.path().join("link")).unwrap();
    let seen = Seen::start(&temp.path().join("link"));
    fs::write(real.join("in/f"), "1").unwrap();
    seen.under(&["in"]);
}

fn count(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() { count(&path) } else { 1 }
        })
        .sum()
}

#[test]
fn ten_thousand_files_stay_bounded() {
    let temp = Temp::new();
    let root = temp.path().join("root");
    dirs(&root, &["last"]);
    let seen = Seen::start(&root);
    for d in 0..400 {
        let dir = root.join(format!("d{d}"));
        fs::create_dir(&dir).unwrap();
        for f in 0..25 {
            fs::write(dir.join(f.to_string()), "x").unwrap();
        }
    }
    // 受け取らないうちは、400 か所を超えて変わっても、`All` の1つにまとまる
    seen.all();
    // 書き終えたあとの変化も、合図になる。そのあと見直せば、全部見つかる
    fs::write(root.join("last/f"), "x").unwrap();
    seen.until(|look| match look {
        Look::All => true,
        Look::Under(places) => places.contains(Path::new("last")),
    });
    assert_eq!(count(&root), 10_001);
}

#[test]
fn more_places_than_the_limit_become_all() {
    let temp = Temp::new();
    let root = temp.path().join("root");
    for d in 0..=MOST_PLACES {
        dirs(&root, &[&format!("d{d}")]);
    }
    let seen = Seen::start(&root);
    for d in 0..=MOST_PLACES {
        fs::write(root.join(format!("d{d}/f")), "x").unwrap();
    }
    // 受け取らずに待つ
    let end = Instant::now() + LIMIT;
    let mut got_all = false;
    while !got_all && Instant::now() < end {
        seen.woken.recv_timeout(LIMIT).unwrap();
        // 1回で受け取るとは限らないので、`All` が出るまで、同じ所を変え直す
        std::thread::sleep(Duration::from_millis(500));
        got_all = seen.watch.take() == Some(Look::All);
        if !got_all {
            for d in 0..=MOST_PLACES {
                fs::write(root.join(format!("d{d}/f")), "y").unwrap();
            }
        }
    }
    assert!(got_all);
}

#[test]
fn root_removed_made_again_and_replaced() {
    let temp = Temp::new();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    let seen = Seen::every(&root, Duration::from_millis(100));

    fs::remove_dir(&root).unwrap();
    seen.all();
    dirs(&root, &["a"]);
    seen.all();
    seen.alive(&root, "a");

    // 別のものに替える
    let other = temp.path().join("other");
    dirs(&other, &["b"]);
    fs::rename(&root, temp.path().join("old")).unwrap();
    fs::rename(&other, &root).unwrap();
    seen.all();
    seen.alive(&root, "b");
}

#[test]
fn root_replaced_is_noticed_without_waiting() {
    let temp = Temp::new();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    let seen = Seen::start(&root);
    fs::rename(&root, temp.path().join("old")).unwrap();
    seen.all();
}

#[test]
fn root_missing_at_start() {
    let temp = Temp::new();
    let root = temp.path().join("later/root");
    let seen = Seen::every(&root, Duration::from_millis(100));
    dirs(&root, &["a"]);
    seen.all();
    seen.alive(&root, "a");
}

#[test]
fn nothing_after_drop() {
    let temp = Temp::new();
    let Seen { watch, woken } = Seen::start(temp.path());
    drop(watch);
    fs::write(temp.path().join("f"), "1").unwrap();
    // `wake` ごと捨てられている
    assert_eq!(woken.recv_timeout(LIMIT), Err(RecvTimeoutError::Disconnected));
}

#[test]
fn sleep_is_seen_from_the_two_clocks() {
    let (wall, mono) = (SystemTime::now(), Instant::now());
    let s = Duration::from_secs;
    let after = |w: u64, m: u64| jumped((wall, mono), (wall + s(w), mono + s(m)));
    assert!(!after(30, 30));
    assert!(!after(35, 30));
    assert!(after(36, 30));
    assert!(after(3600, 30));
    // 時計を進めた、戻した
    assert!(after(20, 30));
    assert!(jumped((wall, mono), (wall - s(60), mono + s(30))));
}
