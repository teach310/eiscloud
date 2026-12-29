//! eisdrive の、本人のフォルダに触る部分。決まりは docs/eisdrive.md の「フォルダに書く」にある。
//!
//! - [`local`]：`eisdrive::ports::Disk` の本物（Linux と macOS）
//! - [`write`]：1つの動きを、直前に確かめ、記録してからする手順と、開き直したときの続き
//!
//! 何を書くかを決めるのは `eisdrive`。ここは、決まったことを、何も消さず、上書きせずにする。

#![forbid(unsafe_code)]

pub mod local;
pub mod write;
