//! フォルダの見張り。気づいたことを、そのまま呼び出し元へ渡す。

use std::path::Path;

use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};

pub fn start(root: &Path, heard: impl FnMut(notify::Result<Event>) + Send + 'static) -> notify::Result<RecommendedWatcher> {
    let mut watcher = RecommendedWatcher::new(heard, Config::default())?;
    watcher.watch(root, RecursiveMode::Recursive)?;
    Ok(watcher)
}
