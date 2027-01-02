//! eisdrive の、フォルダと eiscloud をそろえる部分のうち、決める所。決まりは docs/eisdrive.md にある。
//!
//! ディスクにも、通信にも、時計にも触らない（フォルダに書くのは、`drive-disk/`）。渡された3つの姿（手元の控え、いまのフォルダ、サーバー）から、することの一覧を作る。
//! 1回で全部は決めない。一覧のとおりにしたあと、もう一度見て、することがなくなるまでくり返す。

#![forbid(unsafe_code)]

pub mod consent;
pub mod gate;
/// サーバーと同じ読み書き。写しを作らず、同じファイルを読む
#[path = "../../server/src/json.rs"]
#[allow(dead_code)]
mod json;
pub mod name;
pub mod node;
pub mod off;
pub mod plan;
pub mod ports;
/// サーバーと同じ上限と ID の形
#[path = "../../server/src/protocol.rs"]
#[allow(dead_code)]
mod protocol;
pub mod seen;
pub mod state;
pub mod tree;

pub type Id = String;
/// 中身のハッシュ。4MB ごとの SHA-256（16進）をつなげた文字の SHA-256 の 32 バイトで、ふつうの SHA-256 とは違う。
/// 同期の部品（`client/`）の `FileHash` と同じ値を、フォルダに書く所が計算する
pub type Hash = [u8; 32];
