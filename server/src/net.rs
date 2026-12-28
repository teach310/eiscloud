//! 相手が読まない、送ってこない、のときに、いつまでも待たず、メモリも使いすぎないための部品

use std::collections::HashMap;
use std::io::{Error, ErrorKind, IoSlice, Result};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use hyper::body::Bytes;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{Sleep, sleep};

use crate::accounts::Caller;

/// 書いた分を、相手が少しも読まない時間の上限。少しでも読めば、数え直す
const UNREAD: Duration = Duration::from_secs(30);

/// 相手が読まなくなったら切る接続
pub struct Patient {
    io: TcpStream,
    waiting: Option<Pin<Box<Sleep>>>,
}
impl Patient {
    pub fn new(io: TcpStream) -> Patient {
        Patient { io, waiting: None }
    }
    fn write(
        &mut self,
        cx: &mut Context<'_>,
        write: impl FnOnce(Pin<&mut TcpStream>, &mut Context<'_>) -> Poll<Result<usize>>,
    ) -> Poll<Result<usize>> {
        if let Poll::Ready(done) = write(Pin::new(&mut self.io), cx) {
            self.waiting = None;
            return Poll::Ready(done);
        }
        ready!(self.waiting.get_or_insert_with(|| Box::pin(sleep(UNREAD))).as_mut().poll(cx));
        Poll::Ready(Err(Error::from(ErrorKind::TimedOut)))
    }
}
impl AsyncRead for Patient {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}
impl AsyncWrite for Patient {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<Result<usize>> {
        self.write(cx, |io, cx| io.poll_write(cx, buf))
    }
    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[IoSlice<'_>]) -> Poll<Result<usize>> {
        self.write(cx, |io, cx| io.poll_write_vectored(cx, bufs))
    }
    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// 1つの接続がメモリに持つ量が、これ以下なら「小さい」と数える。ふだんの同期は、これに収まる
const SMALL: usize = 64 * 1024;

/// メモリに持つ量の上限。小さいものと大きいものを別に数える。
/// 大きいものを持ったまま止まる相手がいても、小さな同期は続けられる。1人では、どちらも使い切れない
struct Limits {
    device: usize,
    person: usize,
    total: usize,
}
const SMALLS: Limits = Limits { device: 1024 * 1024, person: 2 * 1024 * 1024, total: 8 * 1024 * 1024 };
const LARGES: Limits = Limits { device: 8 * 1024 * 1024, person: 12 * 1024 * 1024, total: 32 * 1024 * 1024 };

#[derive(Default)]
struct Pool {
    total: usize,
    /// 端末と人の ID ごと
    each: HashMap<String, usize>,
}
impl Pool {
    fn take(&mut self, who: &Caller, size: usize, limits: &Limits) -> bool {
        let has = |id: &str| self.each.get(id).copied().unwrap_or(0) + size;
        if self.total + size > limits.total || has(&who.device) > limits.device || has(&who.person) > limits.person {
            return false;
        }
        self.total += size;
        for id in [&who.device, &who.person] {
            *self.each.entry(id.clone()).or_default() += size;
        }
        true
    }
    fn give(&mut self, who: &Caller, size: usize) {
        self.total = self.total.saturating_sub(size);
        for id in [&who.device, &who.person] {
            if let Some(n) = self.each.get_mut(id) {
                *n = n.saturating_sub(size);
                if *n == 0 {
                    self.each.remove(id);
                }
            }
        }
    }
}
#[derive(Default)]
struct Held {
    small: Pool,
    large: Pool,
}
impl Held {
    fn of(&mut self, size: usize) -> (&mut Pool, &'static Limits) {
        if size <= SMALL { (&mut self.small, &SMALLS) } else { (&mut self.large, &LARGES) }
    }
}
#[derive(Clone, Default)]
pub struct Budget(Arc<Mutex<Held>>);

/// メモリに持っている分。捨てると返る
pub struct Claim {
    budget: Budget,
    who: Caller,
    size: usize,
}
impl Budget {
    fn with<T>(&self, f: impl FnOnce(&mut Held) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
    pub fn claim(&self, who: &Caller) -> Claim {
        Claim { budget: self.clone(), who: who.clone(), size: 0 }
    }
}
impl Claim {
    /// 上限を超えるなら、増やさずに false
    pub fn grow(&mut self, more: usize) -> bool {
        let (who, old, new) = (&self.who, self.size, self.size + more);
        let grown = self.budget.with(|held| {
            held.of(old).0.give(who, old);
            let (pool, limits) = held.of(new);
            if pool.take(who, new, limits) {
                return true;
            }
            // 前の分は、いま返したばかりなので、必ず入る
            let (pool, limits) = held.of(old);
            pool.take(who, old, limits);
            false
        });
        if grown {
            self.size = new;
        }
        grown
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        self.budget.with(|held| held.of(self.size).0.give(&self.who, self.size));
    }
}

/// 相手に渡し終えるまで、数に入れておく返事
pub fn counted(body: Vec<u8>, claim: Claim) -> Bytes {
    struct Counted(Vec<u8>, #[expect(dead_code, reason = "捨てたときに、数から引く")] Claim);
    impl AsRef<[u8]> for Counted {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }
    Bytes::from_owner(Counted(body, claim))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(device: &str, person: &str) -> Caller {
        Caller { person: person.into(), device: device.into(), screen: device.into(), admin: false, moved: false }
    }

    #[test]
    fn 一人が大きいものを持ち続けても_ほかの人は続けられ_捨てると返る() {
        let budget = Budget::default();
        let mut held = Vec::new();
        for n in 0..40 {
            for size in [2 * 1024 * 1024, SMALL] {
                let mut c = budget.claim(&who(&format!("a{}", n % 8), "a"));
                if c.grow(size) {
                    held.push(c);
                }
            }
        }
        assert!(budget.with(|h| h.large.total == LARGES.person && h.small.total == SMALLS.person));
        // 本人は断られ、ほかの人は、小さいものも大きいものも持てる
        assert!(!budget.claim(&who("a9", "a")).grow(1));
        let mut other = budget.claim(&who("b", "two"));
        assert!(other.grow(1) && other.grow(LARGES.device - 1) && !other.grow(1));
        // 断られても、前の分はそのまま
        assert!(budget.with(|h| !h.small.each.contains_key("b") && h.large.each.get("b") == Some(&LARGES.device)));
        assert!(budget.claim(&who("b", "two")).grow(SMALL));
        let body = counted(vec![1, 2], other);
        assert!(!budget.claim(&who("b", "two")).grow(SMALL + 1));
        drop(body);
        assert!(budget.claim(&who("b", "two")).grow(SMALL + 1));
        drop(held);
        assert!(budget.with(|h| h.small.total + h.large.total == 0 && h.small.each.is_empty() && h.large.each.is_empty()));
    }
}
