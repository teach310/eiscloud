//! 自宅クラウドの「データの部屋」。決まりは docs/design.md にある

#![forbid(unsafe_code)]

pub mod accounts;
pub mod app;
pub mod backup;
mod crypto;
pub mod db;
pub mod disk;
pub mod files;
pub mod http;
pub mod json;
pub mod key;
pub mod log;
mod net;
pub mod protocol;
pub mod room;
pub mod seal;
mod seats;
pub mod shelf;
mod worker;
