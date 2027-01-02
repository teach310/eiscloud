//! eisdrive のメニューバーと、設定画面。決まりは docs/eisdrive.md の「メニューバー」と「設定画面」。
//!
//! 何を出すか（[`view`]、[`settings`]）と、答えの受け渡し（[`Board`]）と、絵（[`icon`]）は、OS にも時計にも触らない。
//! Mac の画面に出すのは `mac` だけ。ログには何も書かない。

#![forbid(unsafe_code)]

mod board;
pub mod icon;
#[cfg(target_os = "macos")]
pub mod mac;
pub mod scroll;
pub mod settings;
mod view;
#[cfg(target_os = "macos")]
mod window;

pub use board::Board;
pub use view::{Action, Picture, Reason, Row, Status, View, same_items, view};
