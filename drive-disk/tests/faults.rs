//! 全部の動き × 全部の手 × 落ちる／割り込む、の総当たり。開き直したあと、どの中身も残っていることを見る。

mod common;

use common::*;
use eisdrive_disk::write::{Did, KEEP_OLD, Outcome, Removal, Writer};
use std::cell::RefCell;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const SERVER: &str = "server-new";

struct Case {
    name: &'static str,
    /// 本人が割り込む先
    targets: &'static [&'static str],
    run: fn(&World, &mut Faulted, &mut Told) -> io::Result<()>,
    /// したことが、フォルダに出ている。出ていれば、呼ぶ側に伝わっていなければならない
    happened: fn(&World) -> bool,
    /// 名前か場所を変えるもの（はじめの道）。移ったら、その番号が呼ぶ側に伝わっていなければならない
    movers: &'static [&'static str],
}

fn setup() -> World {
    let world = World::new();
    world.put("d/a.txt", "a0");
    world.put("d/keep.txt", "k0");
    world.put("d/sub/s.txt", "s0");
    world.mkdir("e");
    world
}

fn staged(writer: &mut Faulted) -> io::Result<eisdrive_disk::write::Staged> {
    writer.stage(&mut SERVER.as_bytes(), hash(SERVER), 1_000_000_000, false)
}

fn place(_: &World, w: &mut Faulted, told: &mut Told) -> io::Result<()> {
    let file = staged(w)?;
    let out = w.place("n", file, Path::new("d/new.txt"))?;
    take(w, told, out).map(drop)
}
fn replace(world: &World, w: &mut Faulted, told: &mut Told) -> io::Result<()> {
    let before = world.before("d/a.txt");
    let file = staged(w)?;
    let out = w.replace("n", file, Path::new("d/a.txt"), before)?;
    take(w, told, out).map(drop)
}
fn sweep(world: &World, w: &mut Faulted, told: &mut Told) -> io::Result<()> {
    let before = world.before("d/a.txt");
    let file = staged(w)?;
    let out = w.replace("n", file, Path::new("d/a.txt"), before)?;
    if let Some(Did { old: Some(old), changed: false, .. }) = take(w, told, out)? {
        w.sweep(&old, hash("a0"), 0, KEEP_OLD)?;
    }
    Ok(())
}
fn shift(world: &World, w: &mut Faulted, told: &mut Told, from: &str, to: &str) -> io::Result<()> {
    let before = world.before(from);
    let out = w.rename("n", Path::new(from), Path::new(to), before)?;
    take(w, told, out).map(drop)
}
fn trash(world: &World, w: &mut Faulted, told: &mut Told, path: &str) -> io::Result<()> {
    let all = world.all(path);
    let out = w.trash("n", Path::new(path), all)?;
    take(w, told, out).map(drop)
}

/// 控えの行を消す代わりの1手
fn forget<'a>(w: &Faulted<'_, 'a>) -> impl FnOnce() -> io::Result<()> + use<'a> {
    let (world, control) = (w.disk.world, w.disk.control);
    move || step(world, control, "forget", || Ok(()))
}
fn set_aside(world: &World, w: &mut Faulted, told: &mut Told) -> io::Result<()> {
    let before = world.before("d/a.txt");
    let forget = forget(w);
    let out = w.set_aside("n", Path::new("d/a.txt"), before, forget)?;
    take(w, told, out).map(drop)
}
fn set_aside_and_sweep(world: &World, w: &mut Faulted, told: &mut Told) -> io::Result<()> {
    let before = world.before("d/a.txt");
    let forget = forget(w);
    let out = w.set_aside("n", Path::new("d/a.txt"), before, forget)?;
    if let Some(Did { old: Some(old), changed: false, .. }) = take(w, told, out)? {
        w.sweep(&old, hash("a0"), 0, KEEP_OLD)?;
    }
    Ok(())
}
/// 送らない名前のファイルだけが残ったフォルダを外す
fn remove_folder(world: &World, w: &mut Faulted, told: &mut Told) -> io::Result<()> {
    world.put("f/.DS_Store", "junk");
    let ino = world.before("f").stat.ino;
    let forget = forget(w);
    if let Removal::Kept(kept, _) = w.remove_folder("n", Path::new("f"), ino, forget)? {
        told.kept.push(kept.old);
        w.finish(kept.no)?;
    }
    Ok(())
}

fn group(world: &World, w: &mut Faulted, told: &mut Told, list: &[(&str, &str)]) -> io::Result<()> {
    let mut moves = world.moves(list);
    run_moves(w, told, &mut moves)
}
/// 替えて、`old/` に出てきた前のものを、別の名前で戻す
fn replace_and_restore(world: &World, w: &mut Faulted, told: &mut Told) -> io::Result<()> {
    let before = world.before("d/a.txt");
    let file = staged(w)?;
    let out = w.replace("n", file, Path::new("d/a.txt"), before)?;
    if let Some(Did { old: Some(old), .. }) = take(w, told, out)? {
        let out = w.restore("n", &old, Path::new("d/back.txt"))?;
        take(w, told, out)?;
    }
    Ok(())
}
/// 控えに入れるのを後回しにして、続けて3つ。記録が2件以上残る
fn several(world: &World, w: &mut Faulted, told: &mut Told) -> io::Result<()> {
    let (a, keep) = (world.before("d/a.txt"), world.before("d/keep.txt"));
    let mut outs: Vec<Outcome> = Vec::new();
    let file = staged(w)?;
    outs.push(w.replace("n", file, Path::new("d/a.txt"), a)?);
    let file = staged(w)?;
    outs.push(w.place("n", file, Path::new("d/new.txt"))?);
    outs.push(w.rename("n", Path::new("d/keep.txt"), Path::new("e/keep.txt"), keep)?);
    for out in outs {
        take(w, told, out)?;
    }
    Ok(())
}

fn text(world: &World, path: &str) -> Option<String> {
    world.files("folder").remove(path)
}

fn placed(world: &World) -> bool {
    world.files("folder").iter().any(|(path, text)| !path.starts_with(".eisdrive/") && text == SERVER)
}
fn aside(world: &World) -> bool {
    !world.folder.join("d/a.txt").exists()
}
fn binned(world: &World) -> bool {
    !world.files("bin").is_empty()
}

const CASES: &[Case] = &[
    Case { name: "置く", targets: &["d/new.txt"], run: place, happened: placed, movers: &[] },
    Case { name: "替える", targets: &["d/a.txt"], run: replace, happened: placed, movers: &[] },
    Case { name: "替えて片づける", targets: &["d/a.txt"], run: sweep, happened: placed, movers: &[] },
    Case {
        name: "ファイルを動かす",
        targets: &["d/a.txt", "e/b.txt"],
        run: |w, x, t| shift(w, x, t, "d/a.txt", "e/b.txt"),
        happened: |w| w.read("e/b.txt").as_deref() == Some("a0"),
        movers: &["d/a.txt"],
    },
    Case {
        name: "大文字小文字だけ変える",
        targets: &["d/a.txt", "d/A.txt"],
        run: |w, x, t| shift(w, x, t, "d/a.txt", "d/A.txt"),
        // 区別しないディスクでは、変える前でも d/A.txt が読めるので、一覧に出る名前で見る
        happened: |w| w.files("folder").get("d/A.txt").is_some_and(|text| text == "a0"),
        movers: &["d/a.txt"],
    },
    Case {
        name: "フォルダを動かす",
        targets: &["d/sub", "e/moved"],
        run: |w, x, t| shift(w, x, t, "d/sub", "e/moved"),
        happened: |w| w.read("e/moved/s.txt").as_deref() == Some("s0"),
        movers: &["d/sub"],
    },
    Case {
        name: "フォルダを作る",
        targets: &["e/made"],
        run: |_, w, told| {
            let out = w.make_dir("n", Path::new("e/made"))?;
            take(w, told, out).map(drop)
        },
        happened: |_| false,
        movers: &[],
    },
    Case {
        name: "ファイルをゴミ箱へ", targets: &["d/a.txt"], run: |w, x, t| trash(w, x, t, "d/a.txt"), happened: binned, movers: &[]
    },
    Case {
        name: "フォルダをゴミ箱へ",
        targets: &["d/a.txt", "d/sub", "d"],
        run: |w, x, t| trash(w, x, t, "d"),
        happened: binned,
        movers: &[],
    },
    Case {
        name: "2つを入れ替える",
        targets: &["d/a.txt", "d/keep.txt"],
        run: |w, x, t| group(w, x, t, &[("d/a.txt", "d/keep.txt"), ("d/keep.txt", "d/a.txt")]),
        happened: |w| text(w, "d/keep.txt").is_some_and(|t| t == "a0"),
        movers: &["d/a.txt", "d/keep.txt"],
    },
    Case {
        name: "3つで回る",
        targets: &["d/keep.txt"],
        run: |w, x, t| group(w, x, t, &[("d/a.txt", "d/keep.txt"), ("d/keep.txt", "d/sub/s.txt"), ("d/sub/s.txt", "d/a.txt")]),
        happened: |w| text(w, "d/keep.txt").is_some_and(|t| t == "a0"),
        movers: &["d/a.txt", "d/keep.txt", "d/sub/s.txt"],
    },
    Case {
        name: "フォルダとファイルの入れ替え",
        targets: &["d/a.txt", "d/sub"],
        run: |w, x, t| group(w, x, t, &[("d/a.txt", "d/sub"), ("d/sub", "d/a.txt")]),
        happened: |w| text(w, "d/sub").is_some_and(|t| t == "a0"),
        movers: &["d/a.txt", "d/sub"],
    },
    Case {
        name: "子が親の名前になる",
        targets: &["d/sub"],
        run: |w, x, t| group(w, x, t, &[("d/sub", "d"), ("d", "f"), ("d/a.txt", "f/b.txt")]),
        happened: |w| text(w, "d/s.txt").is_some_and(|t| t == "s0"),
        movers: &["d/sub", "d", "d/a.txt"],
    },
    Case {
        name: "階層をまたいで入れ替える",
        targets: &["d/a.txt"],
        run: |w, x, t| group(w, x, t, &[("d/a.txt", "e"), ("e", "d/a.txt")]),
        happened: |w| text(w, "e").is_some_and(|t| t == "a0"),
        movers: &["d/a.txt", "e"],
    },
    Case {
        name: "実行の印",
        targets: &["d/a.txt"],
        run: |world, w, told| {
            let before = world.before("d/a.txt");
            let out = w.set_mode("n", Path::new("d/a.txt"), true, before)?;
            take(w, told, out).map(drop)
        },
        happened: |_| false,
        movers: &[],
    },
    Case {
        name: "old/ から戻す",
        targets: &["d/back.txt"],
        run: replace_and_restore,
        happened: |w| text(w, "d/back.txt").is_some_and(|t| t == "a0"),
        movers: &[],
    },
    Case {
        name: "印を書く",
        targets: &[],
        run: |_, w, _| {
            w.mark(7, 3)?;
            w.mark(7, 4).map(drop)
        },
        happened: |_| false,
        movers: &[],
    },
    Case { name: "外す", targets: &["d/a.txt"], run: set_aside, happened: aside, movers: &[] },
    Case { name: "外して片づける", targets: &["d/a.txt"], run: set_aside_and_sweep, happened: aside, movers: &[] },
    // 送らない名前のファイル自体には割り込まない（本人が直しても、フォルダと一緒に消す）
    Case { name: "フォルダを外す", targets: &["f", "f/new.txt"], run: remove_folder, happened: |_| false, movers: &[] },
    Case { name: "記録が2件以上", targets: &["d/keep.txt"], run: several, happened: placed, movers: &["d/keep.txt"] },
];

/// はじめの道にあったものの、番号と、入っているフォルダの番号と、名前
fn spot(world: &World, path: &str) -> (u64, u64, String) {
    let full = world.folder.join(path);
    let meta = std::fs::symlink_metadata(&full).unwrap();
    let up = std::fs::symlink_metadata(full.parent().unwrap()).unwrap().ino();
    (meta.ino(), up, full.file_name().unwrap().to_string_lossy().into_owned())
}

/// フォルダの中の、この番号のものの、入っているフォルダの番号と名前
fn find(dir: &Path, ino: u64) -> Option<(u64, String)> {
    let up = std::fs::symlink_metadata(dir).ok()?.ino();
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let meta = entry.path().symlink_metadata().ok()?;
        if meta.ino() == ino {
            return Some((up, entry.file_name().to_string_lossy().into_owned()));
        }
        if let Some(found) = meta.is_dir().then(|| find(&entry.path(), ino)).flatten() {
            return Some(found);
        }
    }
    None
}

#[derive(Clone, Default)]
struct Faults {
    crash: Option<(usize, bool)>,
    meddle: Vec<(usize, Meddle, String)>,
    /// 開き直しの中で
    again_crash: Option<(usize, bool)>,
    again_meddle: Vec<(usize, Meddle, String)>,
    /// 行き先が、前の中身のまま
    untouched: bool,
}

/// 失敗した組み合わせ。1回目で止まらずに数える（手元にないディスクで、何度も回し直さないように）
#[derive(Default)]
struct Failures {
    count: usize,
    first: Vec<String>,
}

impl Drop for Failures {
    fn drop(&mut self) {
        if self.count > 0 && !std::thread::panicking() {
            panic!("失敗した組み合わせ: {}件。はじめの{}件:\n{}", self.count, self.first.len(), self.first.join("\n"));
        }
    }
}

macro_rules! check {
    ($cond:expr, $($why:tt)+) => {
        if !$cond {
            return Err(format!($($why)+));
        }
    };
}

/// 手の名前（はじめの回と、開き直し）
fn run(failures: &mut Failures, case: &Case, faults: &Faults) -> (Vec<&'static str>, Vec<&'static str>) {
    let world = setup();
    let initial = world.contents();
    let outside = world.files("outside");
    let movers: Vec<(u64, u64, String)> = case.movers.iter().map(|p| spot(&world, p)).collect();
    let book = RefCell::new(Book::default());
    let told = RefCell::new(Told::default());
    let session = |control: &RefCell<Control>, act: &dyn Fn(&mut Faulted, &mut Told) -> io::Result<()>| {
        // 開き直すたびに、ディスクも開き直す
        let disk = Faulty { world: &world, disk: world.disk(), control };
        let mut mem = Mem { world: &world, book: &book, control };
        let bin = TestBin { world: &world, control };
        let mut writer = Writer { disk: &disk, journal: &mut mem, bin: &bin };
        act(&mut writer, &mut told.borrow_mut())
    };
    let label = || {
        format!(
            "{}: crash={:?} meddle={:?} again={:?}/{:?}",
            case.name, faults.crash, faults.meddle, faults.again_crash, faults.again_meddle
        )
    };

    let first = RefCell::new(Control { crash: faults.crash, meddle: faults.meddle.clone(), ..Control::default() });
    // 割り込みで、失敗が返ることはある
    let _ = session(&first, &|w, t| (case.run)(&world, w, t));
    let second = RefCell::new(Control { crash: faults.again_crash, meddle: faults.again_meddle.clone(), ..Control::default() });
    let recovered = session(&second, &recover);
    let recovered = if second.borrow().dead {
        session(&RefCell::default(), &recover).map_err(|e| format!("3回目の開き直し: {e}"))
    } else {
        recovered.map_err(|e| format!("開き直し: {e}"))
    };
    let verdict = || -> Result<(), String> {
        recovered?;
        let told = told.into_inner();

        // 1. どの中身も残っている。本人が自分で消したものと、サーバーにあるので片づけたものは除く
        let mut expected = initial;
        let mut outside = outside;
        let mut user = Vec::new();
        let quiet = faults.meddle.is_empty() && faults.again_meddle.is_empty();
        for control in [&first, &second] {
            for m in &control.borrow().meddled {
                user.extend(m.after.difference(&m.before).cloned());
                expected.extend(m.after.difference(&m.before).cloned());
                for gone in m.before.difference(&m.after) {
                    expected.remove(gone);
                }
                outside = m.outside.clone();
            }
        }
        expected.remove("");
        expected.remove("→");
        if case.name == "替えて片づける" || case.name == "外して片づける" {
            expected.remove("a0");
        }
        let now = world.contents();
        for token in &expected {
            check!(now.contains(token), "なくなった中身 {token}\n{:#?}", world.files(""));
        }
        if !told.done.is_empty() && ["置く", "替える", "替えて片づける"].contains(&case.name) && quiet {
            check!(now.contains(SERVER), "置いたはずの中身がない");
        }

        // 2. フォルダの外に触らない
        check!(world.files("outside") == outside, "フォルダの外が変わった");

        // 3. `.eisdrive/old/` に残ったものは、元の内容のままでも、呼ぶ側に伝わっている。本人の直しは、直しとして
        for (path, text) in world.files("folder/.eisdrive/old") {
            let name = path.split('/').next().unwrap();
            check!(told.knows(name), "伝わっていないもの {path} {text}");
            if user.contains(&text) {
                check!(told.keeps(name), "直しと伝わっていない {path} {text}");
            }
        }

        // 4. したことは、呼ぶ側に伝わっている（控えを進められる）
        if (case.happened)(&world) && quiet {
            check!(!told.done.is_empty(), "動かしたのに、伝わっていない");
        }

        if faults.untouched {
            check!(world.read("d/a.txt").as_deref() == Some("a0"), "違うものを入れた");
        }

        // 移ったものは、番号が伝わっている（呼ぶ側が、控えの場所を直せる）
        if quiet {
            let stats = told.done.iter().flat_map(|d| [d.stat, d.other.and_then(|o| o.stat)]).flatten();
            let inos: Vec<u64> = stats.map(|s| s.ino).collect();
            for (ino, up, name) in &movers {
                let moved = find(&world.folder, *ino).is_some_and(|found| found != (*up, name.clone()));
                check!(!moved || inos.contains(ino), "移ったのに伝わっていない {name}");
            }
        }
        // 戻したのなら、そのことも伝わっている（替えた分と合わせて2つ）
        if case.name == "old/ から戻す" && quiet && world.read("d/back.txt").is_some() {
            check!(told.done.len() >= 2, "戻したのに、伝わっていない");
        }

        // 印は、どこで落ちても、前のか後のか、まだないか
        let id = world.files("folder/.eisdrive").remove("id");
        check!(id.as_deref().is_none_or(|id| id == "7 3\n" || id == "7 4\n"), "印が壊れた {id:?}");

        // 5. 片づいている
        check!(book.borrow().records.is_empty(), "記録が残った");
        check!(world.files("folder/.eisdrive/new").is_empty(), "書きかけが残った");
        Ok(())
    };
    if let Err(why) = verdict() {
        failures.count += 1;
        if failures.first.len() < 20 {
            failures.first.push(format!("{}: {why}", label()));
        }
    }

    (first.into_inner().steps, second.into_inner().steps)
}

/// `n` 番目の手の直前の割り込み。ゴミ箱の手の直前に、入っているフォルダがリンクに替わるのは、防げない（PR に書いた）
fn meddles(case: &Case, steps: &[&str]) -> Vec<(usize, Meddle, String)> {
    let mut out = Vec::new();
    for (n, step) in steps.iter().enumerate() {
        // 記録の読み書きはフォルダを見ないので、その前の割り込みと、あとの割り込みは同じになる
        if n > 0 && steps[n - 1].starts_with("journal.") {
            continue;
        }
        for kind in MEDDLES {
            if *step == "bin.put" && kind == Meddle::ParentLink {
                continue;
            }
            out.extend(case.targets.iter().map(|t| (n, kind, t.to_string())));
        }
    }
    out
}

/// 落ちる所。「`n` 番目の手のあと」は「次の手の前」と同じなので、あとで落ちるのは、最後の手だけ
/// （次の手の直前の割り込みがあるときは違うが、呼ぶ側は、割り込みより前の点を使わない）
fn points(steps: &[&str]) -> impl Iterator<Item = (usize, bool)> {
    let last = steps.len().checked_sub(1).map(|n| (n, true));
    (0..steps.len()).map(|n| (n, false)).chain(last)
}

/// 割り込みなしで、どの手の前とあとで落ちても。開き直しの途中でも、もう一度落ちる
#[test]
fn crash_at_every_step() {
    let mut failures = Failures::default();
    for case in CASES {
        let (steps, _) = run(&mut failures, case, &Faults::default());
        assert!(steps.len() > 2, "{}", case.name);
        for crash in points(&steps) {
            let base = Faults { crash: Some(crash), ..Faults::default() };
            let (_, again) = run(&mut failures, case, &base);
            for again_crash in points(&again) {
                run(&mut failures, case, &Faults { again_crash: Some(again_crash), ..base.clone() });
            }
        }
    }
}

/// どの手の直前に本人が割り込んでも。そのあと、どこで落ちても
#[test]
fn meddle_then_crash() {
    let mut failures = Failures::default();
    for case in CASES {
        let (steps, _) = run(&mut failures, case, &Faults::default());
        for meddle in meddles(case, &steps) {
            let base = Faults { meddle: vec![meddle], ..Faults::default() };
            let (steps, _) = run(&mut failures, case, &base);
            let from = base.meddle[0].0;
            for crash in points(&steps).filter(|c| c.0 >= from) {
                run(&mut failures, case, &Faults { crash: Some(crash), ..base.clone() });
            }
        }
    }
}

/// 落ちて、開き直している途中に本人が割り込んでも
#[test]
fn meddle_while_recovering() {
    let mut failures = Failures::default();
    for case in CASES {
        let (steps, _) = run(&mut failures, case, &Faults::default());
        for crash in points(&steps) {
            let base = Faults { crash: Some(crash), ..Faults::default() };
            let (_, again) = run(&mut failures, case, &base);
            for again_meddle in meddles(case, &again) {
                run(&mut failures, case, &Faults { again_meddle: vec![again_meddle], ..base.clone() });
            }
        }
    }
}

fn case(name: &str) -> &'static Case {
    CASES.iter().find(|c| c.name == name).unwrap()
}

/// `name` の手の番号
fn at(steps: &[&str], name: &str) -> Vec<usize> {
    (0..steps.len()).filter(|&n| steps[n] == name).collect()
}

/// 入れ替えでリンクやフォルダが出てきて戻すとき、戻す直前に、本人がもう一度割り込む。そのあと、どこで落ちても
#[test]
fn meddle_again_before_swapping_back() {
    let mut failures = Failures::default();
    let case = case("替える");
    let swap = at(&run(&mut failures, case, &Faults::default()).0, "swap")[0];
    for first in [Meddle::Link, Meddle::Dir] {
        let once = vec![(swap, first, "d/a.txt".to_string())];
        // 戻すための入れ替えがなければ、試験の前提が崩れている
        let steps = run(&mut failures, case, &Faults { meddle: once.clone(), ..Faults::default() }).0;
        let Some(&back) = at(&steps, "swap").get(1) else { panic!("戻していない: {first:?} {steps:?}") };
        for second in MEDDLES {
            let mut meddle = once.clone();
            meddle.push((back, second, "d/a.txt".to_string()));
            let base = Faults { meddle, ..Faults::default() };
            let (steps, _) = run(&mut failures, case, &base);
            for crash in points(&steps).filter(|c| c.0 >= back) {
                run(&mut failures, case, &Faults { crash: Some(crash), ..base.clone() });
            }
        }
    }
}

/// 戻している途中で落ちて、開き直す途中に本人が割り込んでも
#[test]
fn meddle_on_swap_then_while_recovering() {
    let mut failures = Failures::default();
    let case = case("替える");
    let swap = at(&run(&mut failures, case, &Faults::default()).0, "swap")[0];
    for first in [Meddle::Link, Meddle::Dir] {
        let once = Faults { meddle: vec![(swap, first, "d/a.txt".to_string())], ..Faults::default() };
        let (steps, _) = run(&mut failures, case, &once);
        for crash in points(&steps).filter(|c| c.0 >= swap) {
            let base = Faults { crash: Some(crash), ..once.clone() };
            let (_, again) = run(&mut failures, case, &base);
            for again_meddle in meddles(case, &again) {
                run(&mut failures, case, &Faults { again_meddle: vec![again_meddle], ..base.clone() });
            }
        }
    }
}

/// 書きかけを `old/` へ移してから入れ替えるまでの間に、`old/` の中が別のものに替わる。そのあと落ちても、
/// 落ちたあと開き直す前に替わっても
#[test]
fn meddle_in_old_before_the_swap() {
    let mut failures = Failures::default();
    let kinds = [Meddle::Edit, Meddle::AtomicSave, Meddle::Delete, Meddle::Link, Meddle::Dir];
    let case = case("替える");
    let (steps, _) = run(&mut failures, case, &Faults::default());
    let (moved, swap) = (at(&steps, "rename")[0], at(&steps, "swap")[0]);
    for kind in kinds {
        for n in moved + 1..=swap {
            // 入れ替える前の確認（姿と中身の2手）より前に替われば、行き先は変わらない
            let untouched = n <= swap - 2;
            let base = Faults { meddle: vec![(n, kind, "@old".to_string())], untouched, ..Faults::default() };
            let (steps, _) = run(&mut failures, case, &base);
            for crash in points(&steps).filter(|c| c.0 >= n) {
                run(&mut failures, case, &Faults { crash: Some(crash), ..base.clone() });
            }
        }
        // 移したあと、入れ替える前に落ちた
        for crash in (moved..swap).map(|n| (n, true)).chain([(swap, false)]) {
            let base = Faults { crash: Some(crash), ..Faults::default() };
            let (_, again) = run(&mut failures, case, &base);
            let Some(&swap_again) = at(&again, "swap").first() else { continue };
            for n in 0..=swap_again {
                run(&mut failures, case, &Faults { again_meddle: vec![(n, kind, "@old".to_string())], ..base.clone() });
            }
        }
    }
}

#[test]
fn every_case_works() {
    for case in CASES {
        let world = setup();
        let control = RefCell::default();
        let book = RefCell::new(Book::default());
        let disk = Faulty { world: &world, disk: world.disk(), control: &control };
        let mut mem = Mem { world: &world, book: &book, control: &control };
        let bin = TestBin { world: &world, control: &control };
        let mut writer = Writer { disk: &disk, journal: &mut mem, bin: &bin };
        let mut told = Told::default();
        (case.run)(&world, &mut writer, &mut told).unwrap();
        assert!(told.kept.is_empty(), "{}", case.name);
        assert!(told.done.iter().all(|d| !d.changed && d.other.is_none_or(|o| !o.changed)), "{}", case.name);
        assert_eq!(told.done.is_empty(), ["印を書く", "フォルダを外す"].contains(&case.name), "{}", case.name);
        assert!((case.happened)(&world) || case.movers.is_empty() && !case.name.starts_with("old/"), "{}", case.name);
    }
}
