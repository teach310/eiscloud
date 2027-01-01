//! メニューバーの絵。黒と透明だけで描き、明るさは macOS がメニューバーに合わせる。形だけで区別できるようにする。

use crate::Picture;

/// 1辺の点の数。メニューバーでは 22pt になる（Retina で、そのままの大きさ）
pub const SIZE: u32 = 44;

/// RGBA の並び
pub fn draw(picture: Picture) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    // 形は、中心が原点の、1辺 36 の四角で決める
    let unit = 36.0 / SIZE as f32;
    for y in 0..SIZE {
        for x in 0..SIZE {
            // 1つの点を 4×4 に分けて数え、ふちをなめらかにする
            let hits = (0..16)
                .filter(|i| {
                    let px = (x as f32 + (i % 4) as f32 / 4.0 + 0.125) * unit;
                    let py = (y as f32 + (i / 4) as f32 / 4.0 + 0.125) * unit;
                    inside(picture, px - 18.0, py - 18.0)
                })
                .count();
            rgba.extend([0, 0, 0, (hits * 255 / 16) as u8]);
        }
    }
    rgba
}

/// 線分からの距離
fn near(x: f32, y: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    (x - ax - t * dx).hypot(y - ay - t * dy)
}

/// 雪の結晶。同じ形の枝を6本、左右対称に置く。`cut` なら、印を重ねる右下の2本（右下と下）を描かない。
/// 点で切り取らず枝ごと抜くので、切れ端が残らない
fn flake(x: f32, y: f32, cut: bool) -> bool {
    // 上から時計回りの、枝の向き
    const S: f32 = 0.866_025_4;
    const ARMS: [(f32, f32); 6] = [(0.0, -1.0), (S, -0.5), (S, 0.5), (0.0, 1.0), (-S, 0.5), (-S, -0.5)];
    ARMS.iter().enumerate().any(|(i, &(dx, dy))| {
        // 中心から `r` 進み、そこから横へ `side` ずれた点
        let at = |r: f32, side: f32| (r * dx - side * dy, r * dy + side * dx);
        let twig = |side: f32| near(x, y, at(7.6, 0.0), at(11.1, side)) <= 1.3;
        !(cut && (i == 2 || i == 3)) && (near(x, y, (0.0, 0.0), at(15.2, 0.0)) <= 1.45 || twig(4.4) || twig(-4.4))
    })
}

/// 上下の矢印。中心が原点
fn arrows(x: f32, y: f32) -> bool {
    // `tip` は矢の先の向き。上が -1、下が 1
    [(-3.6, -1.0), (3.6, 1.0)].iter().any(|&(cx, tip): &(f32, f32)| {
        let head = |side: f32| near(x, y, (cx, tip * 6.4), (cx + side, tip * 3.0)) <= 1.45;
        near(x, y, (cx, -6.3), (cx, 6.3)) <= 1.5 || head(-3.0) || head(3.0)
    })
}

/// 塗った三角から「！」を抜く。中心が原点
fn warning(x: f32, y: f32) -> bool {
    let corners = [(0.0, -6.6), (7.0, 6.8), (-7.0, 6.8)];
    let sides = [(corners[0], corners[1]), (corners[1], corners[2]), (corners[2], corners[0])];
    let within = sides.iter().all(|&((ax, ay), (bx, by))| (bx - ax) * (y - ay) - (by - ay) * (x - ax) >= 0.0);
    // 角を丸めて、辺の外へ 1.3 広げる
    let triangle = within || sides.iter().any(|&(a, b)| near(x, y, a, b) <= 1.3);
    let mark = near(x, y, (0.0, -2.4), (0.0, 1.3)) <= 1.2 || x.hypot(y - 4.6) <= 1.35;
    triangle && !mark
}

/// 塗った丸から「？」を抜く。中心が原点
fn question(x: f32, y: f32) -> bool {
    let (hx, hy) = (x, y + 2.1);
    let hook = (1.75..=4.45).contains(&hx.hypot(hy)) && !(hx < 0.0 && hy > 0.0);
    let stem = near(x, y, (0.0, 0.7), (0.0, 1.9)) <= 1.35;
    let dot = x.hypot(y - 5.0) <= 1.55;
    x.hypot(y) <= 8.2 && !(hook || stem || dot)
}

/// 塗った角の丸い四角から、縦棒2本を抜く。中心が原点
fn bars(x: f32, y: f32) -> bool {
    const HALF: f32 = 7.4;
    const CORNER: f32 = 1.5;
    let square = (x.abs() - (HALF - CORNER)).max(0.0).hypot((y.abs() - (HALF - CORNER)).max(0.0)) <= CORNER;
    let mark = [-3.4, 3.4].iter().any(|&cx| near(x, y, (cx, -4.2), (cx, 4.2)) <= 2.0);
    square && !mark
}

fn inside(picture: Picture, x: f32, y: f32) -> bool {
    // 印の中心は、右下の (8.9, 8.9)
    let (bx, by) = (x - 8.9, y - 8.9);
    match picture {
        Picture::Synced => flake(x, y, false),
        Picture::Sending => flake(x, y, true) || arrows(bx, by),
        Picture::Stopped => flake(x, y, true) || warning(bx, by),
        Picture::Asking => flake(x, y, true) || question(bx, by),
        Picture::Paused => flake(x, y, true) || bars(bx, by),
    }
}
