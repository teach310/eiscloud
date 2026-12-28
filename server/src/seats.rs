//! 接続の席。登録済みの端末の分と、鍵をまだ確かめていない分を、別に数える。
//!
//! 相手のアドレスでは分けない。Tailscale の中継を通ると、どの相手も同じアドレスに見える。
//! 鍵を確かめる前の席がいっぱいのときに新しく来たら、その中で一番長くいる接続を切って、席を空ける。
//! 登録済みの端末は、つないですぐに鍵を見せて席を移るので、切られるのは、鍵を見せないまま居座るほうになる

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::{mpsc, oneshot};

/// 鍵を確かめる前の接続
const UNKNOWN: usize = 80;
/// 登録済みの端末の接続
const KNOWN: usize = 120;
/// そのうち、1人の分
const PERSON: usize = 40;

struct Entry {
    /// 最後に鍵を確かめた人。まだなら None
    person: Option<String>,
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
        let mut unknown = table.each.iter().filter(|(_, e)| e.person.is_none()).map(|(id, _)| *id);
        if let Some(oldest) = unknown.next().filter(|_| unknown.count() + 1 >= UNKNOWN) {
            table.each.remove(&oldest);
        }
        table.next += 1;
        let id = table.next;
        table.each.insert(id, Entry { person: None, _stay: stay });
        (Seat { table: self.table.clone(), id, _open: self.open.clone() }, leave)
    }
}
impl Seat {
    /// 鍵を確かめた。登録済みの端末の席へ移る。その人の分か、全部の分がいっぱいなら、移らずに false
    pub fn known(&self, person: &str) -> bool {
        let mut table = lock(&self.table);
        let others = |own: bool| {
            let known = table.each.iter().filter(|(id, _)| **id != self.id).filter_map(|(_, e)| e.person.as_deref());
            known.filter(|p| !own || *p == person).count()
        };
        if others(false) >= KNOWN || others(true) >= PERSON {
            return false;
        }
        let Some(entry) = table.each.get_mut(&self.id) else { return false };
        if entry.person.as_deref() != Some(person) {
            entry.person = Some(person.into());
        }
        true
    }
    /// 鍵が違った。中継が、同じ接続を、ほかの相手のために使い回すことがある
    pub fn unknown(&self) {
        if let Some(entry) = lock(&self.table).each.get_mut(&self.id) {
            entry.person = None;
        }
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

    #[test]
    fn 鍵を見せない接続がいくら来ても_登録済みの席は減らず_一番長くいるものから切る() {
        let (seats, mut closed) = Seats::new();
        let gone = |leave: &mut oneshot::Receiver<()>| leave.try_recv() == Err(oneshot::error::TryRecvError::Closed);
        let (mine, mut leave) = seats.sit();
        assert!(mine.known("a"));
        let mut strangers: Vec<_> = (0..UNKNOWN + 5).map(|_| seats.sit()).collect();
        let cut: Vec<bool> = strangers.iter_mut().map(|(_, leave)| gone(leave)).collect();
        assert!(cut[..5].iter().all(|c| *c) && cut[5..].iter().all(|c| !c));
        assert!(!gone(&mut leave));
        // 切られた席は、もう移れない
        assert!(!strangers[0].0.known("b") && strangers[5].0.known("b"));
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
        let sit = |who: &str| Some(seats.sit().0).filter(|seat| seat.known(who));
        let mut held: Vec<Seat> = (0..PERSON).filter_map(|_| sit("a")).collect();
        assert!(held.len() == PERSON && held[0].known("a") && sit("a").is_none());
        for who in ["b", "c"] {
            held.extend((0..PERSON + 5).filter_map(|_| sit(who)));
        }
        assert!(held.len() == KNOWN && sit("d").is_none());
        held.truncate(PERSON);
        held.pop();
        assert!(sit("a").is_some() && sit("d").is_some());
        drop(held);
        assert!(lock(&seats.table).each.is_empty());
    }
}
