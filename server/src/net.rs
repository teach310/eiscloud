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

/// メモリに持つ、本文と返事の量の上限。1台の端末の分と、全部の分
const PER_DEVICE: usize = 8 * 1024 * 1024;
const TOTAL: usize = 32 * 1024 * 1024;

#[derive(Default)]
struct Held {
    total: usize,
    devices: HashMap<String, usize>,
}
#[derive(Clone, Default)]
pub struct Budget(Arc<Mutex<Held>>);

/// メモリに持っている分。捨てると返る
pub struct Claim {
    budget: Budget,
    device: String,
    size: usize,
}
impl Budget {
    fn with<T>(&self, f: impl FnOnce(&mut Held) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
    pub fn claim(&self, device: &str) -> Claim {
        Claim { budget: self.clone(), device: device.into(), size: 0 }
    }
}
impl Claim {
    /// 上限を超えるなら、何もせずに false
    pub fn grow(&mut self, more: usize) -> bool {
        let grown = self.budget.with(|held| {
            let mine = held.devices.get(&self.device).copied().unwrap_or(0);
            if held.total + more > TOTAL || mine + more > PER_DEVICE {
                return false;
            }
            held.total += more;
            held.devices.insert(self.device.clone(), mine + more);
            true
        });
        self.size += if grown { more } else { 0 };
        grown
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        self.budget.with(|held| {
            held.total -= self.size;
            if let Some(mine) = held.devices.get_mut(&self.device) {
                *mine -= self.size;
                if *mine == 0 {
                    held.devices.remove(&self.device);
                }
            }
        });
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

    #[test]
    fn 持てる量は端末ごとと全部で決まり_捨てると返る() {
        let budget = Budget::default();
        let mut a = budget.claim("a");
        assert!(a.grow(PER_DEVICE));
        assert!(!a.grow(1) && !budget.claim("a").grow(1));
        let mut others: Vec<Claim> = (0..3).map(|n| budget.claim(&n.to_string())).collect();
        assert!(others.iter_mut().all(|c| c.grow(PER_DEVICE)));
        assert!(!budget.claim("b").grow(1));
        let body = counted(vec![1, 2], a);
        assert!(!budget.claim("b").grow(1));
        drop(body);
        assert!(budget.claim("b").grow(1));
        drop(others);
        assert!(budget.with(|held| held.total == 0 && held.devices.is_empty()));
    }
}
