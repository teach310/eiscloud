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

fn inside(picture: Picture, x: f32, y: f32) -> bool {
    let r = x.hypot(y);
    let ring = (11.5..=14.5).contains(&r);
    match picture {
        // 輪と、チェックの印
        Picture::Synced => ring || near(x, y, (-6.0, 0.0), (-2.0, 4.5)) <= 1.8 || near(x, y, (-2.0, 4.5), (6.0, -4.0)) <= 1.8,
        // 輪の上下を切り、上下の矢印を入れる
        Picture::Sending => {
            let up = (-6.5..=-3.5).contains(&x) && (-6.0..=6.0).contains(&y) || (-6.0..=-1.0).contains(&y) && (x + 5.0).abs() <= y + 6.5;
            let down = (3.5..=6.5).contains(&x) && (-6.0..=6.0).contains(&y) || (1.0..=6.0).contains(&y) && (x - 5.0).abs() <= 6.5 - y;
            ring && x.abs() > 4.0 || up || down
        }
        // 三角と「！」
        Picture::Stopped => {
            let (top, right, left) = ((0.0, -12.5), (14.0, 11.5), (-14.0, 11.5));
            let edge = near(x, y, top, right).min(near(x, y, right, left)).min(near(x, y, left, top)) <= 1.6;
            edge || near(x, y, (0.0, -3.5), (0.0, 2.5)) <= 1.7 || x.hypot(y - 7.0) <= 2.0
        }
        // 塗った丸から「？」を抜く
        Picture::Asking => {
            let (hx, hy) = (x, y + 3.5);
            let hook = (3.0..=6.0).contains(&hx.hypot(hy)) && !(hx < 0.0 && hy > 0.0);
            let stem = near(x, y, (3.2, -0.3), (0.0, 2.5)) <= 1.5 || near(x, y, (0.0, 2.5), (0.0, 4.0)) <= 1.5;
            let dot = x.hypot(y - 8.5) <= 2.0;
            r <= 15.0 && !(hook || stem || dot)
        }
    }
}
