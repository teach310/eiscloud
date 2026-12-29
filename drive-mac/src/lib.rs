//! eisdrive の、Mac だけの部分。ゴミ箱と、フォルダの見張り。決まりは docs/eisdrive.md にある。
//! ほかの OS では、空のクレート。

#![cfg(target_os = "macos")]
#![forbid(unsafe_code)]

mod trash;
mod watch;

pub use trash::TrashBin;
pub use watch::{Look, MOST_PLACES, Watch, jumped};
