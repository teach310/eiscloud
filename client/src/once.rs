//! 待ち合わせ

use std::cell::RefCell;
use std::future::poll_fn;
use std::pin::pin;
use std::task::Poll;

use tokio::sync::oneshot;

/// 同じ仕事を同時に頼まれたら、1回だけ動かし、結果を分け合う
pub(crate) struct Once<T>(RefCell<Option<Vec<oneshot::Sender<T>>>>);

impl<T> Default for Once<T> {
    fn default() -> Once<T> {
        Once(RefCell::new(None))
    }
}
impl<T: Clone> Once<T> {
    /// 動いていれば、joined を呼んで、終わるのを待つ。動かしていた呼び出しが途中でやめたら、代わりに動かす。
    /// work が終わってから、動いていないことになるまでの間に、ほかの呼び出しは入らない
    pub async fn run(&self, joined: impl Fn(), work: impl AsyncFnOnce() -> T) -> T {
        loop {
            let wait = self.0.borrow_mut().as_mut().map(|waiting| {
                let (tell, wait) = oneshot::channel();
                waiting.push(tell);
                wait
            });
            let Some(wait) = wait else { break };
            joined();
            if let Ok(out) = wait.await {
                return out;
            }
        }
        /// どう終わっても、次を始められるようにする
        struct Running<'a, T>(&'a Once<T>);
        impl<T> Drop for Running<'_, T> {
            fn drop(&mut self) {
                self.0.0.borrow_mut().take();
            }
        }
        *self.0.borrow_mut() = Some(Vec::new());
        let running = Running(self);
        let out = work().await;
        let waiting = self.0.borrow_mut().take();
        drop(running);
        for tell in waiting.into_iter().flatten() {
            let _ = tell.send(out.clone());
        }
        out
    }
}

pub(crate) enum First<A, B> {
    A(A),
    B(B),
}
/// 先に終わったほう。もう片方は、そこでやめる
pub(crate) async fn first<A, B>(a: impl Future<Output = A>, b: impl Future<Output = B>) -> First<A, B> {
    let (mut a, mut b) = (pin!(a), pin!(b));
    poll_fn(|cx| {
        if let Poll::Ready(v) = a.as_mut().poll(cx) {
            return Poll::Ready(First::A(v));
        }
        b.as_mut().poll(cx).map(First::B)
    })
    .await
}
