//! 端末の側の同期の部品。`src/client/`（TypeScript）と同じ動きをする。決まりは docs/design.md にある。
//!
//! - OS に依るのは、手元の記録を本人だけのものにする所だけ（`store.rs`）。通信、時計、乱数、別のスレッドは、使う側が渡す（[`outside`]）。
//!   本物は [`http`] にある
//! - 1つのスレッドで動かす。件もファイルの中身も、丸ごとメモリに載せない
//! - 待っている途中で呼び出しをやめても、手元の記録は「そこで落ちた」ときと同じ姿になる

#![forbid(unsafe_code)]

pub mod bodies;
pub mod cloud;
mod enqueue;
pub mod error;
mod file_hash;
pub mod files;
mod folder;
pub mod http;
/// サーバーと同じ読み書き。写しを作らず、同じファイルを読む
#[path = "../../server/src/json.rs"]
pub mod json;
mod once;
pub mod outside;
/// サーバーと同じ上限と ID の形
#[path = "../../server/src/protocol.rs"]
pub mod protocol;
mod receive;
mod recover;
pub mod store;
mod wire;

pub use bodies::{Body, FileHash, file_hash};
pub use cloud::{Cloud, GroupView, Held, ItemFile, ItemView, NewFile, Options, Outcome, Presence, Unknown, Writer};
pub use error::{Changed, Code, Error, PlaceError, Result, WriteError};
pub use files::{FileState, FileView, Progress};
pub use folder::Added;
pub use store::Forgot;
pub use wire::{Device, FileRef, History, Me, Person, Trash, Trashed, Usage, Version};
