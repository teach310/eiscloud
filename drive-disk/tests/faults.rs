//! 全部の動き × 全部の手 × 落ちる／割り込む、の総当たり。開き直したあと、どの中身も残っていることを見る。

mod common;

use common::*;
use eisdrive_disk::write::{Did, KEEP_OLD, Writer};
use std::cell::RefCell;
use std::io;
use std::path::Path;

const SERVER: &str = "server-new";

struct Case {
    name: &'static str,
    /// 本人が割り込む先
    targets: &'static [&'static str],
    run: fn(&World, &mut Faulted, &mut Told) -> io::Result<()>,
    /// したことが、フォルダに出ている。出ていれば、呼ぶ側に伝わっていなければならない
    happened: fn(&World) -> bool,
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

fn placed(world: &World) -> bool {
    world.files("folder").iter().any(|(path, text)| !path.starts_with(".eisdrive/") && text == SERVER)
}
fn binned(world: &World) -> bool {
    !world.files("bin").is_empty()
}

const CASES: &[Case] = &[
    Case { name: "置く", targets: &["d/new.txt"], run: place, happened: placed },
    Case { name: "替える", targets: &["d/a.txt"], run: replace, happened: placed },
    Case { name: "替えて片づける", targets: &["d/a.txt"], run: sweep, happened: placed },
    Case {
        name: "ファイルを動かす",
        targets: &["d/a.txt", "e/b.txt"],
        run: |w, x, t| shift(w, x, t, "d/a.txt", "e/b.txt"),
        happened: |w| w.read("e/b.txt").as_deref() == Some("a0"),
    },
    Case {
        name: "大文字小文字だけ変える",
        targets: &["d/a.txt", "d/A.txt"],
        run: |w, x, t| shift(w, x, t, "d/a.txt", "d/A.txt"),
        happened: |w| w.read("d/A.txt").as_deref() == Some("a0"),
    },
    Case {
        name: "フォルダを動かす",
        targets: &["d/sub", "e/moved"],
        run: |w, x, t| shift(w, x, t, "d/sub", "e/moved"),
        happened: |w| w.read("e/moved/s.txt").as_deref() == Some("s0"),
    },
    Case {
        name: "フォルダを作る",
        targets: &["e/made"],
        run: |_, w, told| {
            let out = w.make_dir("n", Path::new("e/made"))?;
            take(w, told, out).map(drop)
        },
        happened: |_| false,
    },
    Case { name: "ファイルをゴミ箱へ", targets: &["d/a.txt"], run: |w, x, t| trash(w, x, t, "d/a.txt"), happened: binned },
    Case { name: "フォルダをゴミ箱へ", targets: &["d/a.txt", "d/sub", "d"], run: |w, x, t| trash(w, x, t, "d"), happened: binned },
];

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

/// 手の名前（はじめの回と、開き直し）
fn run(case: &Case, faults: &Faults) -> (Vec<&'static str>, Vec<&'static str>) {
    let world = setup();
    let initial = world.contents();
    let outside = world.files("outside");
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
    if second.borrow().dead {
        session(&RefCell::default(), &recover).unwrap_or_else(|e| panic!("{}: 3回目の開き直し: {e}", label()));
    } else {
        recovered.unwrap_or_else(|e| panic!("{}: 開き直し: {e}", label()));
    }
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
    if case.name == "替えて片づける" {
        expected.remove("a0");
    }
    let now = world.contents();
    for token in &expected {
        assert!(now.contains(token), "{}: なくなった中身 {token}\n{:#?}", label(), world.files(""));
    }
    if !told.done.is_empty() && ["置く", "替える", "替えて片づける"].contains(&case.name) && quiet {
        assert!(now.contains(SERVER), "{}: 置いたはずの中身がない", label());
    }

    // 2. フォルダの外に触らない
    assert_eq!(world.files("outside"), outside, "{}: フォルダの外が変わった", label());

    // 3. `.eisdrive/old/` に残ったものは、元の内容のままでも、呼ぶ側に伝わっている。本人の直しは、直しとして
    for (path, text) in world.files("folder/.eisdrive/old") {
        let name = path.split('/').next().unwrap();
        assert!(told.knows(name), "{}: 伝わっていないもの {path} {text}", label());
        if user.contains(&text) {
            assert!(told.keeps(name), "{}: 直しと伝わっていない {path} {text}", label());
        }
    }

    // 4. したことは、呼ぶ側に伝わっている（控えを進められる）
    if (case.happened)(&world) && quiet {
        assert!(!told.done.is_empty(), "{}: 動かしたのに、伝わっていない", label());
    }

    if faults.untouched {
        assert_eq!(world.read("d/a.txt").as_deref(), Some("a0"), "{}: 違うものを入れた", label());
    }

    // 5. 片づいている
    assert!(book.borrow().records.is_empty(), "{}: 記録が残った", label());
    assert!(world.files("folder/.eisdrive/new").is_empty(), "{}: 書きかけが残った", label());

    (first.into_inner().steps, second.into_inner().steps)
}

/// `n` 番目の手の直前の割り込み。ゴミ箱の手の直前に、入っているフォルダがリンクに替わるのは、防げない（PR に書いた）
fn meddles(case: &Case, steps: &[&str]) -> Vec<(usize, Meddle, String)> {
    let mut out = Vec::new();
    for (n, step) in steps.iter().enumerate() {
        for kind in MEDDLES {
            if *step == "bin.put" && kind == Meddle::ParentLink {
                continue;
            }
            out.extend(case.targets.iter().map(|t| (n, kind, t.to_string())));
        }
    }
    out
}

fn points(steps: &[&str]) -> impl Iterator<Item = (usize, bool)> {
    (0..steps.len()).flat_map(|n| [(n, false), (n, true)])
}

/// 割り込みなしで、どの手の前とあとで落ちても。開き直しの途中でも、もう一度落ちる
#[test]
fn crash_at_every_step() {
    for case in CASES {
        let (steps, _) = run(case, &Faults::default());
        assert!(steps.len() > 2, "{}", case.name);
        for crash in points(&steps) {
            let base = Faults { crash: Some(crash), ..Faults::default() };
            let (_, again) = run(case, &base);
            for again_crash in points(&again) {
                run(case, &Faults { again_crash: Some(again_crash), ..base.clone() });
            }
        }
    }
}

/// どの手の直前に本人が割り込んでも。そのあと、どこで落ちても
#[test]
fn meddle_then_crash() {
    for case in CASES {
        let (steps, _) = run(case, &Faults::default());
        for meddle in meddles(case, &steps) {
            let base = Faults { meddle: vec![meddle], ..Faults::default() };
            let (steps, _) = run(case, &base);
            let from = base.meddle[0].0;
            for crash in points(&steps).filter(|c| c.0 >= from) {
                run(case, &Faults { crash: Some(crash), ..base.clone() });
            }
        }
    }
}

/// 落ちて、開き直している途中に本人が割り込んでも
#[test]
fn meddle_while_recovering() {
    for case in CASES {
        let (steps, _) = run(case, &Faults::default());
        for crash in points(&steps) {
            let base = Faults { crash: Some(crash), ..Faults::default() };
            let (_, again) = run(case, &base);
            for again_meddle in meddles(case, &again) {
                run(case, &Faults { again_meddle: vec![again_meddle], ..base.clone() });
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
    let case = case("替える");
    let swap = at(&run(case, &Faults::default()).0, "swap")[0];
    for first in [Meddle::Link, Meddle::Dir] {
        let once = vec![(swap, first, "d/a.txt".to_string())];
        let back = at(&run(case, &Faults { meddle: once.clone(), ..Faults::default() }).0, "swap")[1];
        for second in MEDDLES {
            let mut meddle = once.clone();
            meddle.push((back, second, "d/a.txt".to_string()));
            let base = Faults { meddle, ..Faults::default() };
            let (steps, _) = run(case, &base);
            for crash in points(&steps).filter(|c| c.0 >= back) {
                run(case, &Faults { crash: Some(crash), ..base.clone() });
            }
        }
    }
}

/// 戻している途中で落ちて、開き直す途中に本人が割り込んでも
#[test]
fn meddle_on_swap_then_while_recovering() {
    let case = case("替える");
    let swap = at(&run(case, &Faults::default()).0, "swap")[0];
    for first in [Meddle::Link, Meddle::Dir] {
        let once = Faults { meddle: vec![(swap, first, "d/a.txt".to_string())], ..Faults::default() };
        let (steps, _) = run(case, &once);
        for crash in points(&steps).filter(|c| c.0 >= swap) {
            let base = Faults { crash: Some(crash), ..once.clone() };
            let (_, again) = run(case, &base);
            for again_meddle in meddles(case, &again) {
                run(case, &Faults { again_meddle: vec![again_meddle], ..base.clone() });
            }
        }
    }
}

/// 書きかけを `old/` へ移してから入れ替えるまでの間に、`old/` の中が別のものに替わる。そのあと落ちても、
/// 落ちたあと開き直す前に替わっても
#[test]
fn meddle_in_old_before_the_swap() {
    let kinds = [Meddle::Edit, Meddle::AtomicSave, Meddle::Delete, Meddle::Link, Meddle::Dir];
    let case = case("替える");
    let (steps, _) = run(case, &Faults::default());
    let (moved, swap) = (at(&steps, "rename")[0], at(&steps, "swap")[0]);
    for kind in kinds {
        for n in moved + 1..=swap {
            // 入れ替える前の確認（姿と中身の2手）より前に替われば、行き先は変わらない
            let untouched = n <= swap - 2;
            let base = Faults { meddle: vec![(n, kind, "@old".to_string())], untouched, ..Faults::default() };
            let (steps, _) = run(case, &base);
            for crash in points(&steps).filter(|c| c.0 >= n) {
                run(case, &Faults { crash: Some(crash), ..base.clone() });
            }
        }
        // 移したあと、入れ替える前に落ちた
        for crash in (moved..swap).map(|n| (n, true)).chain([(swap, false)]) {
            let base = Faults { crash: Some(crash), ..Faults::default() };
            let (_, again) = run(case, &base);
            let Some(&swap_again) = at(&again, "swap").first() else { continue };
            for n in 0..=swap_again {
                run(case, &Faults { again_meddle: vec![(n, kind, "@old".to_string())], ..base.clone() });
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
        assert_eq!((told.done.len(), told.kept.len()), (1, 0), "{}", case.name);
        assert!(!told.done[0].changed, "{}", case.name);
    }
}
