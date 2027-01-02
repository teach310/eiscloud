use eisdrive_menu::scroll::{Seen, near, offset, origin};

const DOCUMENT: f64 = 2000.0;

/// `top` まで送った、高さ 500 の画面
fn at(top: f64) -> Seen {
    let seen = Seen::default().next(DOCUMENT, 0.0, 480.0, 500.0);
    seen.next(DOCUMENT, origin(DOCUMENT, 500.0, top), 480.0, 500.0)
}

#[test]
fn 開いたときは_いちばん上() {
    let seen = Seen::default().next(0.0, 0.0, 480.0, 500.0);
    assert_eq!(seen.top, 0.0);
    assert_eq!(origin(DOCUMENT, 500.0, seen.top), 1500.0);
}

#[test]
fn 大きさを替えても_上からの位置は変わらない() {
    for top in [0.0, 300.0] {
        let mut seen = at(top);
        let mut y = origin(DOCUMENT, 500.0, top);
        // OS が原点をそのままにしても、直しても、同じ。少しずつ替えるのをくり返す
        for height in [480.0, 400.0, 300.0, 450.0, 700.0, 500.0] {
            for left in [y, DOCUMENT - height, 0.0] {
                assert_eq!(seen.next(DOCUMENT, left, 480.0, height).top, top, "{height} {left}");
            }
            seen = seen.next(DOCUMENT, y, 480.0, height);
            y = origin(DOCUMENT, height, seen.top);
            // 写し直したあとに見ても、同じ
            seen = seen.next(DOCUMENT, y, 480.0, height);
            assert_eq!(seen.top, top);
        }
    }
}

#[test]
fn 幅だけを替えても_位置は変わらない() {
    assert_eq!(at(300.0).next(DOCUMENT, 0.0, 600.0, 500.0).top, 300.0);
}

#[test]
fn いちばん下より先は見せない() {
    // いちばん下まで送ってから広げる
    let seen = at(1500.0).next(DOCUMENT, 0.0, 480.0, 800.0);
    let y = origin(DOCUMENT, 800.0, seen.top);
    assert_eq!((y, offset(DOCUMENT, y, 800.0)), (0.0, 1200.0));
    // 中身が画面より小さい
    assert_eq!(origin(800.0, 800.0, 100.0), 0.0);
    // はね返りで、上にはみ出す
    assert_eq!(offset(DOCUMENT, 1600.0, 500.0), 0.0);
}

#[test]
fn 作る行は_見える範囲と上下1画面分() {
    let rows = || std::iter::repeat_n(44.0, 1000);
    for top in [0.0, 10_000.0, 43_540.0] {
        let found = near(rows(), 20.0, top, 500.0);
        assert!(found.len() <= 36, "{}", found.len());
        // 番号は続いていて、位置は番号どおり
        assert!(found.windows(2).all(|w| w[1].0 == w[0].0 + 1));
        assert!(found.iter().all(|&(i, y)| y == 20.0 + 44.0 * i as f64));
        // 上下1画面分を、すきまなく覆う
        let (first, last) = (found[0].1, found[found.len() - 1].1 + 44.0);
        assert!(first <= (top - 500.0).max(20.0), "{top}");
        assert!(last >= (top + 1000.0).min(20.0 + 44_000.0), "{top}");
    }
}

#[test]
fn 高さの違う行と_行がないとき() {
    let found = near([26.0, 40.0, 78.0, 44.0, 44.0, 44.0], 20.0, 150.0, 50.0);
    // 100 から 250 にかかるもの
    assert_eq!(found, [(2, 86.0), (3, 164.0), (4, 208.0)]);
    assert!(near([], 20.0, 0.0, 500.0).is_empty());
}
