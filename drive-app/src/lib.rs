//! eisdrive の部品を、くり返し見直す1つのアプリにつなぐ。OS に依らない部分。決まりは docs/eisdrive.md の「回すアプリ」。
//!
//! ゴミ箱、質問と様子を見せる口、フォルダの合図の出どころは、呼ぶ側が渡す。ログには何も書かない。

#![forbid(unsafe_code)]

pub mod folders;
mod lock;
pub mod pace;
mod pause;
mod run;
pub mod setup;
pub mod status;

use std::io;
use std::rc::Rc;
use std::sync::Arc;

use eiscloud_client::http::{Http, System};
use eiscloud_client::outside::{Net, Outside};

pub use eisdrive_menu::{Reason, Status};
pub use eisdrive_sync::{Area, Note, Why};
pub use folders::{AreaFolders, Closed, Folder, Listing, Refused, Switch, Switched};
pub use lock::{Lock, lock};
pub use pause::is_paused;
pub use run::{Front, Options, Signals, run};
pub use setup::{Config, Request, setup};

/// 通信と、時計などの本物を、サーバーの URL から作る。通信用のスレッドの中で呼ぶ
pub type Connector = Arc<dyn Fn(&str) -> io::Result<(Rc<dyn Net>, Rc<dyn Outside>)> + Send + Sync>;

/// 本物の通信
pub fn connector() -> Connector {
    Arc::new(|url| {
        let net: Rc<dyn Net> = Rc::new(Http::new(url).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "url"))?);
        let outside: Rc<dyn Outside> = Rc::new(System);
        Ok((net, outside))
    })
}
