//! 送れなかった分。間を空けて捨てると、前の版が見え、見直しがフォルダと比べて、もう一度書く。
//!
//! 捨てると、通信の部品にあるファイルの中身も消える。捨ててよいのは、中身がほかにもあると分かるものだけ。

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::rc::Rc;

use eiscloud_client::{Code, Held};

use crate::Stuck;
use crate::work::{Work, failed};

const FIRST_MS: i64 = 60_000;
const MOST_MS: i64 = 60 * 60_000;
/// 見に行く間隔
const STEP_MS: u64 = 1000;

struct Wait {
    delay: i64,
    due: i64,
    /// 捨てた。次に同じ件が断られたら、間を延ばす
    done: bool,
}

#[derive(Default)]
pub(crate) struct Waits(RefCell<HashMap<(String, String), Wait>>);

/// 質問への答えの件。断られたら捨てる。消す変更だけが届くので、ほかの端末が聞く
fn answer(h: &Held) -> bool {
    eisdrive::consent::read(&h.data).is_some()
}

/// この端末がフォルダを読んで書いたものは、中身がフォルダにある（そのあと本人が直すか消すかしたのは、本人の操作）。
/// サーバーを控えから戻したときに残ったもの（`r-`）は、ほかの端末が書いた版で、フォルダにないことがある。
/// まとまりが見えないときに捨てると、まだ送っていないファイルまで消える。ほかの理由は、起きないはずなので残す
fn discardable(h: &Held) -> bool {
    answer(h) || (!h.key.starts_with("r-") && matches!(h.reason, Code::NoFile | Code::Invalid))
}

impl Work {
    fn held_here(&self) -> io::Result<BTreeMap<(String, String), Vec<Held>>> {
        let mut out: BTreeMap<(String, String), Vec<Held>> = BTreeMap::new();
        self.cloud
            .each_held(None, |h| {
                if self.groups.iter().any(|(_, g)| *g == h.group) {
                    out.entry((h.group.clone(), h.id.clone())).or_default().push(h);
                }
            })
            .map_err(|e| failed(e.0))?;
        Ok(out)
    }

    pub fn stuck(&self) -> io::Result<Vec<Stuck>> {
        let held = self.held_here()?.into_iter();
        Ok(held
            .filter_map(|((group, id), rows)| {
                let area = self.groups.iter().find(|(_, g)| *g == group)?.0;
                let kept = rows.iter().find(|h| !discardable(h));
                let reason = kept.or(rows.first())?.reason;
                Some(Stuck { area, id, reason, kept: kept.is_some() })
            })
            .collect())
    }

    pub async fn keep_discarding(self: Rc<Self>) {
        loop {
            // 読めなければ、次の回で
            let _ = self.discard_due().await;
            self.outside.sleep(STEP_MS).await;
        }
    }

    async fn discard_due(&self) -> io::Result<()> {
        for (at, rows) in self.held_here()? {
            if !rows.iter().all(discardable) || !self.ready(&at.0)? {
                continue;
            }
            if !rows.iter().all(answer) && !self.due(at) {
                continue;
            }
            for h in rows {
                self.cloud.discard_held(&h.key).await.map_err(|e| failed(e.0))?;
            }
            self.signal();
        }
        Ok(())
    }

    fn due(&self, at: (String, String)) -> bool {
        let now = self.outside.now();
        let mut waits = self.waits.0.borrow_mut();
        let wait = waits.entry(at).or_insert(Wait { delay: FIRST_MS, due: now + FIRST_MS, done: false });
        if wait.done {
            // 前に捨ててから間があれば、はじめから
            let delay = if now - wait.due <= 2 * MOST_MS { (wait.delay * 2).min(MOST_MS) } else { FIRST_MS };
            *wait = Wait { delay, due: now + delay, done: false };
        }
        wait.done = now >= wait.due;
        wait.done
    }
}

#[cfg(test)]
mod tests {
    use eiscloud_client::protocol::Scope;
    use eiscloud_client::{Code, Held};

    use super::discardable;

    #[test]
    fn ここにしかないかもしれないものは_捨てない() {
        let held = |key: &str, reason, data: &str| Held {
            key: key.into(),
            service: "drive".into(),
            group: "g".into(),
            id: "i".into(),
            data: data.into(),
            scope: Scope::Private,
            reason,
            wrote_at: 0,
            files: Vec::new(),
        };
        let answer = r#"{"v":1,"k":"a","at":1,"ok":[]}"#;
        for reason in [Code::NoFile, Code::Invalid] {
            assert!(discardable(&held("uid", reason, "{}")));
            // サーバーを控えから戻したときに残ったもの
            assert!(!discardable(&held("r-ver", reason, "{}")));
        }
        for reason in [Code::NotFound, Code::ScopeChanged, Code::Unseen, Code::Forbidden] {
            assert!(!discardable(&held("uid", reason, "{}")));
            assert!(discardable(&held("uid", reason, answer)));
        }
    }
}
