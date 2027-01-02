//! eisdrive の「見直し」1回分。フォルダとサーバーを見て（[`eisdrive::plan`]）、決めて、書く（[`eisdrive_disk::write`]）。
//! 決まりは docs/eisdrive.md の「つなぐ部分」にある。
//!
//! 全部を呼んだスレッドで、順に行う。時計と乱数は、呼ぶ側から渡す。

#![forbid(unsafe_code)]

mod act;
mod engine;
mod folders;
mod old;
mod remote;

pub use eisdrive_store::Area;
pub use engine::{AdoptError, Engine, Note, OffError, Report, State, Stop, Why};
pub use folders::Books;
pub use remote::{Fetched, Remote};
