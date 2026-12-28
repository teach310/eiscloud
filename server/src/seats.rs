//! 接続の席。登録済みの端末の分と、鍵をまだ確かめていない分を、別に数える。
//!
//! 相手のアドレスでは分けない。Tailscale の中継を通ると、どの相手も同じアドレスに見える。
//! 鍵を確かめる前の席がいっぱいのときに新しく来たら、その中で一番長くいる接続を切って、席を空ける。
//! 登録済みの端末は、つないですぐに鍵を見せて席を移るので、切られるのは、鍵を見せないまま居座るほうになる

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::{mpsc, oneshot};

use crate::accounts::Caller;

/// 鍵を確かめる前の接続
const UNKNOWN: usize = 80;
/// 登録済みの端末の接続
const KNOWN: usize = 120;
/// そのうち、1人の分
const PERSON: usize = 40;

struct Entry {
    /// 最後に鍵を確かめた、人と端末。まだなら None
    who: Option<(String, String)>,
    /// 登録を始めた。番号を使ったのに、鍵を渡す前に切る、ということをしない
    registering: bool,
    /// 捨てると、その接続に「切る」と伝わる
    _stay: oneshot::Sender<()>,
}
#[derive(Default)]
struct Table {
    next: u64,
    /// 来た順
    each: BTreeMap<u64, Entry>,
}
pub struct Seats {
    table: Arc<Mutex<Table>>,
    open: mpsc::Sender<()>,
}
/// 1つの接続の席。捨てると空く
pub struct Seat {
    table: Arc<Mutex<Table>>,
    id: u64,
    /// 全部の席が空いたことを、止めるときに知るため
    _open: mpsc::Sender<()>,
}
fn lock(table: &Mutex<Table>) -> MutexGuard<'_, Table> {
    table.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Seats {
    /// 2つ目は、Seats も席も全部なくなると、閉じる
    pub fn new() -> (Seats, mpsc::Receiver<()>) {
        let (open, closed) = mpsc::channel(1);
        (Seats { table: Arc::default(), open }, closed)
    }
    /// 新しい接続の席。2つ目が返ったら、席は、もうほかの接続に渡っている
    pub fn sit(&self) -> (Seat, oneshot::Receiver<()>) {
        let (stay, leave) = oneshot::channel();
        let mut table = lock(&self.table);
        let unknown = || table.each.iter().filter(|(_, e)| e.who.is_none());
        if unknown().count() >= UNKNOWN
            && let Some(oldest) = unknown().find(|(_, e)| !e.registering).map(|(id, _)| *id)
        {
            table.each.remove(&oldest);
        }
        table.next += 1;
        let id = table.next;
        table.each.insert(id, Entry { who: None, registering: false, _stay: stay });
        (Seat { table: self.table.clone(), id, _open: self.open.clone() }, leave)
    }
    /// いま席にいる、登録済みの端末
    pub fn devices(&self) -> BTreeSet<String> {
        lock(&self.table).each.values().filter_map(|e| Some(e.who.as_ref()?.1.clone())).collect()
    }
    /// 端末の接続を、全部切る
    pub fn leave(&self, devices: &BTreeSet<String>) {
        lock(&self.table).each.retain(|_, e| !e.who.as_ref().is_some_and(|(_, device)| devices.contains(device)));
    }
}
impl Seat {
    /// 鍵を確かめた。登録済みの端末の席へ移る。その人の分か、全部の分がいっぱいなら、移らずに false
    pub fn known(&self, me: &Caller) -> bool {
        let mut table = lock(&self.table);
        let others = |own: bool| {
            let known = table.each.iter().filter(|(id, _)| **id != self.id).filter_map(|(_, e)| e.who.as_ref());
            known.filter(|(person, _)| !own || *person == me.person).count()
        };
        if others(false) >= KNOWN || others(true) >= PERSON {
            return false;
        }
        let Some(entry) = table.each.get_mut(&self.id) else { return false };
        entry.registering = false;
        if !entry.who.as_ref().is_some_and(|(_, device)| *device == me.device) {
            entry.who = Some((me.person.clone(), me.device.clone()));
        }
        true
    }
    /// 鍵が違った。中継が、同じ接続を、ほかの相手のために使い回すことがある
    pub fn unknown(&self) {
        if let Some(entry) = lock(&self.table).each.get_mut(&self.id) {
            (entry.who, entry.registering) = (None, false);
        }
    }
    /// 登録の仕事を始める。もう切られていたら false。だめだったら unknown に戻す
    pub fn register(&self) -> bool {
        lock(&self.table).each.get_mut(&self.id).map(|entry| entry.registering = true).is_some()
    }
}
impl Drop for Seat {
    fn drop(&mut self) {
        lock(&self.table).each.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(person: &str) -> Caller {
        Caller { person: person.into(), device: format!("{person}-1"), screen: String::new(), admin: false, moved: false }
    }
    fn gone(leave: &mut oneshot::Receiver<()>) -> bool {
        leave.try_recv() == Err(oneshot::error::TryRecvError::Closed)
    }

    #[test]
    fn 鍵を見せない接続がいくら来ても_登録済みの席は減らず_一番長くいるものから切る() {
        let (seats, mut closed) = Seats::new();
        let (mine, mut leave) = seats.sit();
        assert!(mine.known(&who("a")));
        let mut strangers: Vec<_> = (0..UNKNOWN + 5).map(|_| seats.sit()).collect();
        let cut: Vec<bool> = strangers.iter_mut().map(|(_, leave)| gone(leave)).collect();
        assert!(cut[..5].iter().all(|c| *c) && cut[5..].iter().all(|c| !c));
        assert!(!gone(&mut leave));
        // 切られた席は、もう移れない
        assert!(!strangers[0].0.known(&who("b")) && strangers[5].0.known(&who("b")));
        // 鍵が違えば、来た順の、元の場所に戻る
        mine.unknown();
        let _new = (seats.sit(), seats.sit());
        assert!(gone(&mut leave));
        drop((mine, strangers, _new, seats));
        assert_eq!(closed.try_recv(), Err(mpsc::error::TryRecvError::Disconnected));
    }

    #[test]
    fn 一人では_登録済みの席を使い切れない() {
        let (seats, _closed) = Seats::new();
        let sit = |name: &str| Some(seats.sit().0).filter(|seat| seat.known(&who(name)));
        let mut held: Vec<Seat> = (0..PERSON).filter_map(|_| sit("a")).collect();
        assert!(held.len() == PERSON && held[0].known(&who("a")) && sit("a").is_none());
        for name in ["b", "c"] {
            held.extend((0..PERSON + 5).filter_map(|_| sit(name)));
        }
        assert!(held.len() == KNOWN && sit("d").is_none());
        held.truncate(PERSON);
        held.pop();
        assert!(sit("a").is_some() && sit("d").is_some());
        drop(held);
        assert!(lock(&seats.table).each.is_empty());
    }

    #[test]
    fn 外した端末の席だけが空き_登録を始めた席は_あふれても切らない() {
        let (seats, _closed) = Seats::new();
        let mut held: Vec<_> = ["a", "a", "b"].into_iter().map(|name| (seats.sit(), name)).collect();
        assert!(held.iter().all(|((seat, _), name)| seat.known(&who(name))));
        assert_eq!(seats.devices(), ["a-1", "b-1"].map(String::from).into());
        seats.leave(&["a-1".to_owned()].into());
        assert_eq!(held.iter_mut().map(|((_, leave), _)| gone(leave)).collect::<Vec<_>>(), [true, true, false]);
        assert_eq!(seats.devices(), ["b-1".to_owned()].into());

        let ((mine, mut leave), (other, mut cut)) = (seats.sit(), seats.sit());
        assert!(mine.register());
        let strangers: Vec<_> = (0..UNKNOWN).map(|_| seats.sit()).collect();
        assert!(!gone(&mut leave) && gone(&mut cut) && !other.register());
        // だめだったら、ほかと同じ扱いに戻る
        mine.unknown();
        let _new = (seats.sit(), strangers);
        assert!(gone(&mut leave));
    }
}
