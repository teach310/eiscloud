//! eisdrive の、本人のフォルダに触る部分。決まりは docs/eisdrive.md の「フォルダに書く」にある。
//!
//! - [`local`]：`eisdrive::ports::Disk` の本物（Linux と macOS）
//! - [`write`]：1つの動きを、直前に確かめ、記録してからする手順と、開き直したときの続き
//!
//! 何を書くかを決めるのは `eisdrive`。ここは、決まったことを、本人のものを何も消さず、上書きせずにする。

#![forbid(unsafe_code)]

/// ハッシュの決め方は、同期の部品と同じ。写しを作らず、同じファイルを読む
#[path = "../../client/src/file_hash.rs"]
#[allow(dead_code)]
mod file_hash;
pub mod local;
/// サーバーと同じ上限（`file_hash` が使う）
#[path = "../../server/src/protocol.rs"]
#[allow(dead_code)]
mod protocol;
pub mod write;
