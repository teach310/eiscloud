//! 自宅クラウドの「データの部屋」。決まりは docs/design.md にある

#![forbid(unsafe_code)]

pub mod accounts;
pub mod app;
mod crypto;
pub mod db;
pub mod http;
pub mod json;
mod log;
pub mod protocol;
pub mod room;
mod worker;
