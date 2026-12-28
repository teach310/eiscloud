//! 試作の共通部分。画面の部品に関わらないものを全部ここに置く。
//! 同期やサーバーとの通信は入れない。

pub mod autostart;
pub mod bench;
pub mod cli;
pub mod control;
pub mod icon;
pub mod keychain;
pub mod names;
pub mod place;
pub mod scan;
pub mod settings;
pub mod trashcan;
pub mod tray;
pub mod watch;

/// 作り直したときに実行ファイルの中身（ad-hoc 署名のもと）を変えるための印
pub const BUILD_TAG: &str = match option_env!("EISDRIVE_BUILD_TAG") {
    Some(tag) => tag,
    None => "既定",
};

/// 常駐中の見張り。気づいたことは捨てる（同期はしないため）。
/// 本番に近いメモリになるよう、中身の控えも持ち続ける
pub struct Resident {
    _watcher: Option<notify::RecommendedWatcher>,
    _snapshot: scan::Snapshot,
}

pub fn watch_resident() -> Resident {
    let root = place::watched();
    let watcher = watch::start(&root, |_| {}).inspect_err(|e| eprintln!("見張れない: {e}")).ok();
    Resident { _watcher: watcher, _snapshot: scan::scan(&root).unwrap_or_default() }
}
