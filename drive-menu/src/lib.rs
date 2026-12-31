//! eisdrive のメニューバー。窓は作らず、全部をメニューの中で見せる。決まりは docs/eisdrive.md の「メニューバー」。
//!
//! 何を出すか（[`view`]）と、答えの受け渡し（[`Board`]）と、絵（[`icon`]）は、OS にも時計にも触らない。
//! メニューバーに出すのは `mac` だけ。ログには何も書かない。

#![forbid(unsafe_code)]

mod board;
pub mod icon;
#[cfg(target_os = "macos")]
pub mod mac;
mod view;

pub use board::Board;
pub use view::{Action, Picture, Reason, Row, Status, View, same_items, view};
