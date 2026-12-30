//! eisdrive の、Mac だけの部分。ゴミ箱、フォルダの見張り、時刻の差。決まりは docs/eisdrive.md にある。
//! ほかの OS では、空のクレート。

#![cfg(target_os = "macos")]
// unsafe は `memory` の1つの呼び出しだけ
#![deny(unsafe_code)]

mod memory;
mod trash;
mod watch;
mod zone;

pub use memory::release_memory;
pub use trash::TrashBin;
pub use watch::{Look, MOST_PLACES, Watch, jumped};
pub use zone::utc_offset_ms;
