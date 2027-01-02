//! 設定画面の縦の送り。見えている位置と、部品を作る行を決める。OS に触らない。
//!
//! 位置は「上からどれだけ送ったか」で持つ。Mac の中身の座標は下が原点なので、[`offset`] と [`origin`] で直す。

/// 原点が `y` のときの、上からの位置
pub fn offset(document: f64, y: f64, visible: f64) -> f64 {
    (document - y - visible).max(0.0)
}

/// 上から `top` の所を見せる原点。中身の外は見せない
pub fn origin(document: f64, visible: f64, top: f64) -> f64 {
    (document - visible - top).max(0.0)
}

/// 最後に見た、上からの位置と、見える大きさ
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Seen {
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

impl Seen {
    /// いまの原点と見える大きさを見たあとの値。大きさが替わった直後の原点は、OS が動かしたものなので読まず、
    /// 覚えている位置を保つ
    pub fn next(self, document: f64, y: f64, width: f64, height: f64) -> Seen {
        let same = width == self.width && height == self.height;
        let top = if same { offset(document, y, height) } else { self.top };
        Seen { top, width, height }
    }
}

/// 部品を作る行。見えている範囲と、その上下それぞれ1画面分にかかるもの。
/// `heights` は上から順の高さ、`margin` はいちばん上の余白。返すのは、行の番号と、中身の上端からの位置
pub fn near(heights: impl IntoIterator<Item = f64>, margin: f64, top: f64, visible: f64) -> Vec<(usize, f64)> {
    let (from, to) = (top - visible, top + visible * 2.0);
    let mut at = margin;
    let mut out = Vec::new();
    for (index, height) in heights.into_iter().enumerate() {
        if at >= to {
            break;
        }
        if at + height > from {
            out.push((index, at));
        }
        at += height;
    }
    out
}
