//! 見直しの結果などから、本人に見せる様子を決める。時計には触らない。迷ったら「同期済み」にしない。

use eisdrive_link::{Code, Outcome};
use eisdrive_menu::{Reason, Status};
use eisdrive_store::Area;
use eisdrive_sync::{State, Stop};

/// 様子を決める材料
#[derive(Clone, Debug, Default)]
pub struct Facts<'a> {
    /// いちばん新しい同期の結果
    pub outcome: Option<Outcome>,
    /// 同期が失敗し続けて、決めた時間（30秒）がたった
    pub unreachable: bool,
    /// 見直しの結果。まだなければ空
    pub folders: &'a [(Area, State)],
    /// そろえるフォルダの数
    pub expected: usize,
    /// まだ送れていない変更の数。読めなければ None
    pub pending: Option<i64>,
    /// 送れなかった分の理由と、自動では捨てないか。読めなければ None
    pub held: Option<&'a [(Code, bool)]>,
    /// サーバーに置く場所がなくて、まだ送れていないファイルがあるか。読めなければ None
    pub full: Option<bool>,
    /// 本人に見せることのうち、そろわないもの
    pub unsynced: usize,
    /// この回にしたことの数
    pub done: usize,
    /// することが決まっていて、待っているものがある（[`eisdrive_sync::Report::waiting`]）
    pub waiting: bool,
    /// 中身を受け取っている途中か、変わった所をまだ確認し終えていない
    pub settling: bool,
}

fn of_stop(stop: Stop) -> Reason {
    match stop {
        Stop::NotAdopted => Reason::NotStarted,
        Stop::Missing => Reason::FolderMissing,
        Stop::Replaced => Reason::FolderReplaced,
        Stop::Empty => Reason::FolderEmpty,
        Stop::OtherTerminal => Reason::OtherTerminal,
        Stop::NotReady => Reason::Waiting,
        Stop::Recovery => Reason::Recovery,
        Stop::Records => Reason::Records,
        Stop::Failed(std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded) => Reason::DiskFull,
        Stop::Failed(_) => Reason::Error,
    }
}

/// 小さいほど先に見せる。本人が直せるもの（登録、フォルダの様子、置き場）が先
fn rank(reason: Reason) -> u8 {
    match reason {
        Reason::Unregistered => 0,
        Reason::FolderMissing => 1,
        Reason::FolderReplaced => 2,
        Reason::FolderEmpty => 3,
        Reason::OtherTerminal => 4,
        Reason::NotStarted => 5,
        Reason::DiskFull => 6,
        Reason::ServerFull => 7,
        Reason::Restarting => 8,
        Reason::Records => 9,
        Reason::Recovery => 10,
        Reason::Error => 11,
        Reason::Offline => 12,
        Reason::Waiting => 13,
    }
}

/// 止める理由が2つ以上あれば、先に見せるほう
pub fn first(reasons: impl IntoIterator<Item = Reason>) -> Option<Reason> {
    reasons.into_iter().min_by_key(|&r| rank(r))
}

/// サーバーに置く場所がなくて、送れていないものがある
fn server_full(facts: &Facts<'_>) -> bool {
    facts.full == Some(true) || facts.held.is_some_and(|held| held.iter().any(|&(code, _)| code == Code::Full))
}

/// 送っている途中か。見せる様子は、ほかの止まっている理由が先になるので、材料から決める。
/// つながらない、登録が外れた、置き場がいっぱいのときは、送れていない変更が残り続けるので、途中にしない
pub fn sending(facts: &Facts<'_>) -> bool {
    facts.pending.is_some_and(|pending| pending > 0)
        && facts.outcome != Some(Outcome::Unregistered)
        && !facts.unreachable
        && !server_full(facts)
}

pub fn status(facts: &Facts<'_>) -> Status {
    let stops = facts.folders.iter().filter_map(|&(_, state)| match state {
        State::Stopped(stop) => Some(of_stop(stop)),
        State::Running => None,
    });
    let others = [
        (facts.outcome == Some(Outcome::Unregistered)).then_some(Reason::Unregistered),
        server_full(facts).then_some(Reason::ServerFull),
        facts.unreachable.then_some(Reason::Offline),
    ];
    if let Some(reason) = first(stops.chain(others.into_iter().flatten())) {
        return Status::Stopped(reason);
    }
    let (Some(pending), Some(held), Some(_)) = (facts.pending, facts.held, facts.full) else {
        return Status::Stopped(Reason::Records);
    };
    let kept = held.iter().filter(|(_, kept)| *kept).count();
    let left = (kept + facts.unsynced) as u64;
    if pending > 0 {
        return Status::Sending { left: pending as u64 };
    }
    if left > 0 {
        return Status::Unsent { left };
    }
    let settled = !facts.settling
        && !facts.waiting
        && facts.done == 0
        && held.is_empty()
        && facts.outcome == Some(Outcome::Ok)
        && facts.expected > 0
        && facts.folders.len() == facts.expected;
    if settled { Status::Synced } else { Status::Checking }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;

    const RUNNING: (Area, State) = (Area::Mine, State::Running);

    fn good(folders: &[(Area, State)]) -> Facts<'_> {
        Facts {
            outcome: Some(Outcome::Ok),
            folders,
            expected: folders.len(),
            pending: Some(0),
            held: Some(&[]),
            full: Some(false),
            ..Facts::default()
        }
    }

    #[test]
    fn そろっていると言うのは_残りが何もないときだけ() {
        let folders = [RUNNING, (Area::Family, State::Running)];
        assert_eq!(status(&good(&folders)), Status::Synced);
        // 材料を1つずつ、全部の組み合わせで崩す
        let outcomes = [None, Some(Outcome::Ok), Some(Outcome::Offline), Some(Outcome::Error)];
        let held: [&[(Code, bool)]; 3] = [&[], &[(Code::Invalid, false)], &[(Code::NotFound, true)]];
        for outcome in outcomes {
            for held in held {
                for bits in 0..256u32 {
                    let bit = |n: u32| bits >> n & 1 == 1;
                    let facts = Facts {
                        outcome,
                        held: Some(held),
                        pending: Some(i64::from(bit(0))),
                        unsynced: usize::from(bit(1)),
                        done: usize::from(bit(2)),
                        settling: bit(3),
                        expected: 2 + usize::from(bit(4)),
                        folders: if bit(5) { &[] } else { &folders },
                        unreachable: false,
                        waiting: bit(6),
                        full: Some(bit(7)),
                    };
                    let want = bits == 0 && held.is_empty() && outcome == Some(Outcome::Ok);
                    assert_eq!(status(&facts) == Status::Synced, want, "{facts:?}");
                    let kept = held.iter().any(|h| h.1) || bit(1);
                    let shown = match status(&facts) {
                        Status::Sending { .. } => bit(0),
                        Status::Unsent { .. } => !bit(0) && kept,
                        Status::Synced | Status::Checking => !bit(0) && !kept,
                        Status::Stopped(reason) => reason == Reason::ServerFull && bit(7),
                        Status::Paused => false,
                    };
                    assert_eq!(status(&facts) == Status::Stopped(Reason::ServerFull), bit(7), "{facts:?}");
                    assert!(shown, "{facts:?}");
                }
            }
        }
    }

    #[test]
    fn 送っている途中かは_見せる様子によらない() {
        let folders = [(Area::Mine, State::Stopped(Stop::NotReady)), (Area::Family, State::Running)];
        let busy = Facts { pending: Some(3), ..good(&folders) };
        assert_eq!(status(&busy), Status::Stopped(Reason::Waiting));
        assert!(sending(&busy), "片方が止まっていても、もう片方は送っている");
        let full = [(Code::Full, true)];
        for facts in [
            Facts { unreachable: true, ..busy.clone() },
            Facts { outcome: Some(Outcome::Unregistered), ..busy.clone() },
            Facts { full: Some(true), ..busy.clone() },
            Facts { held: Some(&full), ..busy.clone() },
            Facts { pending: Some(0), ..busy.clone() },
            Facts { pending: None, ..busy.clone() },
        ] {
            assert!(!sending(&facts), "{facts:?}");
        }
    }

    #[test]
    fn 止まる理由() {
        let cases = [
            (Stop::NotAdopted, Reason::NotStarted),
            (Stop::Missing, Reason::FolderMissing),
            (Stop::Replaced, Reason::FolderReplaced),
            (Stop::Empty, Reason::FolderEmpty),
            (Stop::OtherTerminal, Reason::OtherTerminal),
            (Stop::NotReady, Reason::Waiting),
            (Stop::Recovery, Reason::Recovery),
            (Stop::Records, Reason::Records),
            (Stop::Failed(ErrorKind::StorageFull), Reason::DiskFull),
            (Stop::Failed(ErrorKind::Other), Reason::Error),
        ];
        for (stop, reason) in cases {
            let folders = [(Area::Mine, State::Stopped(stop))];
            assert_eq!(status(&good(&folders)), Status::Stopped(reason), "{stop:?}");
            // 登録が外れていれば、それが先
            let removed = Facts { outcome: Some(Outcome::Unregistered), ..good(&folders) };
            assert_eq!(status(&removed), Status::Stopped(Reason::Unregistered));
        }
        let folders = [(Area::Mine, State::Stopped(Stop::NotReady)), (Area::Family, State::Stopped(Stop::Empty))];
        assert_eq!(status(&good(&folders)), Status::Stopped(Reason::FolderEmpty));
        let full = [(Code::Full, true)];
        let folders = [RUNNING];
        let facts = Facts { held: Some(&full), unreachable: true, ..good(&folders) };
        assert_eq!(status(&facts), Status::Stopped(Reason::ServerFull));
        let facts = Facts { unreachable: true, pending: Some(3), ..good(&folders) };
        assert_eq!(status(&facts), Status::Stopped(Reason::Offline));
        assert_eq!(status(&Facts { pending: None, ..good(&folders) }), Status::Stopped(Reason::Records));
        // まだ送れていないファイルに場所がなければ、「送っています」にしない。つながらないより先
        let facts = Facts { full: Some(true), unreachable: true, pending: Some(3), ..good(&folders) };
        assert_eq!(status(&facts), Status::Stopped(Reason::ServerFull));
        assert_eq!(status(&Facts { full: None, ..good(&folders) }), Status::Stopped(Reason::Records));
        assert_eq!(status(&Facts { full: None, unreachable: true, ..good(&folders) }), Status::Stopped(Reason::Offline));
        // 置き場は本人が直せるので、待つか調べるしかないものより先
        for stop in [Stop::Recovery, Stop::Records, Stop::Failed(ErrorKind::Other)] {
            let folders = [(Area::Mine, State::Stopped(stop))];
            assert_eq!(status(&Facts { full: Some(true), ..good(&folders) }), Status::Stopped(Reason::ServerFull), "{stop:?}");
        }
        let full = Facts { full: Some(true), ..good(&folders) };
        assert_eq!(status(&Facts { pending: None, ..full.clone() }), Status::Stopped(Reason::ServerFull));
        assert_eq!(status(&Facts { held: None, ..full }), Status::Stopped(Reason::ServerFull));
        // フォルダの様子は、置き場より先
        let missing = [(Area::Mine, State::Stopped(Stop::Missing))];
        assert_eq!(status(&Facts { full: Some(true), ..good(&missing) }), Status::Stopped(Reason::FolderMissing));
        // 送れなかった分が読めないときも、そろっていると言わない。ほかの理由があれば、そちらが先
        let unread = Facts { held: None, ..good(&folders) };
        assert_eq!(status(&unread), Status::Stopped(Reason::Records));
        let removed = Facts { outcome: Some(Outcome::Unregistered), ..unread.clone() };
        assert_eq!(status(&removed), Status::Stopped(Reason::Unregistered));
        assert_eq!(status(&Facts { unreachable: true, ..unread }), Status::Stopped(Reason::Offline));
        let missing = [(Area::Mine, State::Stopped(Stop::Missing))];
        assert_eq!(status(&Facts { held: None, ..good(&missing) }), Status::Stopped(Reason::FolderMissing));
    }

    #[test]
    fn 一度つながらないだけでは_つながりませんにしない() {
        let folders = [RUNNING];
        let facts = Facts { outcome: Some(Outcome::Offline), ..good(&folders) };
        assert_eq!(status(&facts), Status::Checking);
        assert_eq!(status(&Facts { unreachable: true, ..facts }), Status::Stopped(Reason::Offline));
    }
}
