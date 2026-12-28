//! メニューバーの絵。色ではなく形で状態を分ける（メニューバーは明暗で色が変わるため）。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Waiting,
    Syncing,
    Failed,
}

impl Status {
    pub const ALL: [Status; 3] = [Status::Waiting, Status::Syncing, Status::Failed];

    pub fn label(self) -> &'static str {
        match self {
            Status::Waiting => "待ち",
            Status::Syncing => "同期中",
            Status::Failed => "失敗",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Status::Waiting => "waiting",
            Status::Syncing => "syncing",
            Status::Failed => "failed",
        }
    }

    pub fn from_key(key: &str) -> Option<Status> {
        Status::ALL.into_iter().find(|s| s.key() == key)
    }
}

pub const SIZE: u32 = 36;

/// 黒と透明だけの RGBA。macOS が、メニューバーの明暗に合わせて塗る
pub fn draw(status: Status) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            // 1つの点を 4×4 に分けて数え、ふちをなめらかにする
            let hits = (0..16)
                .filter(|i| {
                    let px = x as f32 + (i % 4) as f32 / 4.0 + 0.125;
                    let py = y as f32 + (i / 4) as f32 / 4.0 + 0.125;
                    inside(status, px - 18.0, py - 18.0)
                })
                .count();
            rgba.extend([0, 0, 0, (hits * 255 / 16) as u8]);
        }
    }
    rgba
}

fn inside(status: Status, x: f32, y: f32) -> bool {
    let r = x.hypot(y);
    let ring = (11.5..=14.5).contains(&r);
    match status {
        Status::Waiting => ring || r <= 4.0,
        // 輪の2か所を切り、上下の矢印を入れる
        Status::Syncing => {
            let up = (-6.5..=-3.5).contains(&x) && (-6.0..=6.0).contains(&y) || (-6.0..=-1.0).contains(&y) && (x + 5.0).abs() <= y + 6.5;
            let down = (3.5..=6.5).contains(&x) && (-6.0..=6.0).contains(&y) || (1.0..=6.0).contains(&y) && (x - 5.0).abs() <= 6.5 - y;
            ring && x.abs() > 4.0 || up || down
        }
        Status::Failed => ring || x.abs() <= 1.8 && (-8.0..=2.0).contains(&y) || x.hypot(y - 6.5) <= 2.2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 三つの絵は大きさが正しく互いに違う() {
        let icons = Status::ALL.map(draw);
        for icon in &icons {
            assert_eq!(icon.len(), (SIZE * SIZE * 4) as usize);
            assert!(icon.chunks(4).any(|p| p[3] == 255) && icon.chunks(4).any(|p| p[3] == 0));
        }
        assert!(icons[0] != icons[1] && icons[1] != icons[2] && icons[0] != icons[2]);
    }

    #[test]
    fn 名前から状態に戻せる() {
        for s in Status::ALL {
            assert_eq!(Status::from_key(s.key()), Some(s));
        }
        assert_eq!(Status::from_key("x"), None);
    }
}
