//! いつ見直すか。時計には触らない。時刻は、どれも同じ時計のミリ秒。

#[derive(Clone, Copy, Debug)]
pub struct Times {
    /// 合図のあと、まとめて待つ
    pub gather: i64,
    /// 合図が続いても、最初の合図からこれで見る
    pub most: i64,
    /// 前の見直しにかかった時間の、この倍は空ける
    pub factor: i64,
    /// 空ける時間の上限
    pub spacing: i64,
    /// 落ち着いてからこれだけ何もなければ、使い終わったメモリを返す
    pub rest: i64,
}
impl Default for Times {
    fn default() -> Times {
        Times { gather: 500, most: 5000, factor: 4, spacing: 30_000, rest: 10_000 }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Waiting {
    /// 終了か、本人の答え
    pub urgent: bool,
    /// まだ見ていない合図の、最初と最後の時刻
    pub signals: Option<(i64, i64)>,
    /// 前の見直しが終わった時刻と、かかった時間
    pub last: Option<(i64, i64)>,
    /// ほかに見ると決めた時刻（`Report::next` など）
    pub at: Option<i64>,
}

/// 次に見るまで眠る時間。0 なら、いま見る。見るものがなければ None
pub fn wait(times: &Times, now: i64, waiting: &Waiting) -> Option<i64> {
    let Some((ended, took)) = waiting.last else { return Some(0) };
    // 時計が後ろに飛んだ。前の時刻を待つと固まるので、すぐ見て、時刻を取り直す
    if waiting.urgent || now < ended || waiting.signals.is_some_and(|(first, last)| now < first || now < last) {
        return Some(0);
    }
    let gathered = waiting.signals.map(|(first, last)| last.saturating_add(times.gather).min(first.saturating_add(times.most)));
    let due = [gathered, waiting.at].into_iter().flatten().min()?;
    let floor = ended.saturating_add(took.saturating_mul(times.factor).clamp(0, times.spacing));
    Some(due.max(floor).saturating_sub(now).max(0))
}

/// いつ、使い終わったメモリを返すか。何かあったあとに落ち着いたら、1回だけ
#[derive(Debug)]
pub struct Rest {
    /// 前に返したあとで、何かあった。はじめは、開くのに使った分がある
    stirred: bool,
    /// 返す時刻。落ち着いていない間は、ない
    at: Option<i64>,
}
impl Default for Rest {
    fn default() -> Rest {
        Rest { stirred: true, at: None }
    }
}
impl Rest {
    /// 合図が届いたか、見直しで何かした。落ち着くのを待ち直す
    pub fn stirred(&mut self) {
        (self.stirred, self.at) = (true, None);
    }
    /// 見直しの回のあとに呼ぶ。`calm` は、この回は何もせず、送っている途中でも、確認の途中でもない。
    /// 何もない回がくり返しても、返す時刻は延ばさない
    pub fn looked(&mut self, times: &Times, now: i64, calm: bool) {
        if !calm {
            self.at = None;
        } else if self.stirred && self.at.is_none() {
            self.at = Some(now.saturating_add(times.rest));
        }
    }
    /// 返すまで眠る時間。0 なら、いま返して [`Rest::released`] を呼ぶ。返すものがなければ None
    pub fn wait(&self, now: i64) -> Option<i64> {
        self.at.map(|at| at.saturating_sub(now).max(0))
    }
    pub fn released(&mut self) {
        (self.stirred, self.at) = (false, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(signals: Option<(i64, i64)>, took: i64, at: Option<i64>) -> Waiting {
        Waiting { urgent: false, signals, last: Some((1000, took)), at }
    }

    #[test]
    fn 合図をまとめて待つ() {
        let t = Times::default();
        let wait = |now, w: Waiting| wait(&t, now, &w);
        assert_eq!(wait(0, Waiting::default()), Some(0), "はじめ");
        assert_eq!(wait(2000, after(None, 0, None)), None, "何もない");
        assert_eq!(wait(2000, after(Some((2000, 2000)), 0, None)), Some(500));
        assert_eq!(wait(2400, after(Some((2000, 2400)), 0, None)), Some(500));
        assert_eq!(wait(6900, after(Some((2000, 6900)), 0, None)), Some(100), "最初の合図から5秒");
        assert_eq!(wait(7000, after(Some((2000, 7000)), 0, None)), Some(0));
    }

    #[test]
    fn かかった時間の4倍は空ける() {
        let t = Times::default();
        assert_eq!(wait(&t, 1000, &after(Some((900, 900)), 2000, None)), Some(8000));
        assert_eq!(wait(&t, 1000, &after(Some((900, 900)), 60_000, None)), Some(30_000), "上限");
        assert_eq!(wait(&t, 1000, &after(None, 2000, Some(1000))), Some(8000), "決めた時刻にも効く");
        let urgent = Waiting { urgent: true, ..after(None, 60_000, None) };
        assert_eq!(wait(&t, 1000, &urgent), Some(0), "終了と答えは待たない");
    }

    #[test]
    fn 決めた時刻に見る() {
        let t = Times::default();
        assert_eq!(wait(&t, 1000, &after(None, 0, Some(61_000))), Some(60_000));
        assert_eq!(wait(&t, 1000, &after(Some((1000, 1000)), 0, Some(61_000))), Some(500));
    }

    #[test]
    fn 時計が飛んでも_固まらず_回し続けない() {
        let t = Times::default();
        assert_eq!(wait(&t, 10, &after(None, 0, Some(61_000))), Some(0), "後ろ");
        assert_eq!(wait(&t, 5000, &after(Some((9000, 9000)), 0, None)), Some(0), "合図より前");
        assert_eq!(wait(&t, i64::MAX / 2, &after(None, 0, Some(61_000))), Some(0), "前");
        // 1回見たあとは、また先の時刻まで眠る
        let next = Waiting { last: Some((10, 0)), at: Some(60_010), ..Waiting::default() };
        assert_eq!(wait(&t, 10, &next), Some(60_000));
    }

    #[test]
    fn 返すのは_何かあって落ち着いたあとの1回だけ() {
        let t = Times::default();
        let mut rest = Rest::default();
        assert_eq!(rest.wait(0), None, "見直すまでは返さない");
        // 開いたあと、確認の途中は返さない
        rest.looked(&t, 100, false);
        assert_eq!(rest.wait(100), None);
        rest.looked(&t, 35_000, true);
        assert_eq!(rest.wait(35_000), Some(t.rest));
        // 何もない見直しがはさまっても、時刻は延びない
        rest.looked(&t, 40_000, true);
        assert_eq!(rest.wait(40_000), Some(t.rest - 5000));
        assert_eq!(rest.wait(45_000), Some(0));
        rest.released();
        // 静かな間は、何回見直しても返さない
        for now in (60_000..3_600_000).step_by(60_000) {
            rest.looked(&t, now, true);
            assert_eq!(rest.wait(now), None);
        }
        // 合図が届いたら、落ち着いたあとにもう1回
        rest.stirred();
        assert_eq!(rest.wait(4_000_000), None);
        rest.looked(&t, 4_000_000, true);
        // 待っている間にまた何かあれば、待ち直す
        rest.stirred();
        assert_eq!(rest.wait(4_010_000), None);
        rest.looked(&t, 4_020_000, true);
        rest.looked(&t, 4_021_000, false);
        assert_eq!(rest.wait(4_031_000), None, "落ち着いていない");
        rest.looked(&t, 4_050_000, true);
        assert_eq!(rest.wait(4_060_000), Some(0));
    }
}
