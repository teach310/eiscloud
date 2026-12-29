//! ゴミ箱。`NSFileManager` に頼む。Finder に頼む方法は、許可の窓が出るので使わない。

use eisdrive::ports::Bin;
use objc2::rc::autoreleasepool;
use objc2_foundation::{NSFileManager, NSString, NSURL};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// ゴミ箱のフォルダがまだないディスクで、同時に移すと、OS が断ることがある（3328）。1つずつにする
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Mac のゴミ箱。どのスレッドから呼んでもよい。
///
/// 返すのは、OS が返した移した先の道。ゴミ箱の中は探さない。
/// 絶対の道でないもの、`..` のある道、UTF-8 でない道、リンク、ないものは、OS を呼ぶ前に断る。
/// 途中のフォルダがリンクなら、OS はその先のものを移す。呼ぶ側が確認する。
///
/// 失敗なら、元のまま残る。ただし、OS が成功と言ったのに場所を返さなかったときもエラーにするので、
/// **エラーでも、元がもうないことがある**。呼ぶ側は、失敗のあとに、元の道を見直して気づくこと。
///
/// エラーには、道も、名前も、OS の message も入れない。
#[derive(Debug, Default, Clone, Copy)]
pub struct TrashBin;

impl Bin for TrashBin {
    fn put(&self, path: &Path) -> io::Result<PathBuf> {
        let refuse = |why| io::Error::new(io::ErrorKind::InvalidInput, why);
        if !path.is_absolute() {
            return Err(refuse("not an absolute path"));
        }
        if path.components().any(|c| c == Component::ParentDir) || path.file_name().is_none() {
            return Err(refuse("not a plain path"));
        }
        // 後ろの `/` を残すと、リンクをたどって調べてしまう
        let path: PathBuf = path.components().collect();
        let text = path.to_str().ok_or_else(|| refuse("not UTF-8"))?;
        if text.contains('\0') {
            return Err(refuse("not a plain path"));
        }
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        // 順番を待つ間に替わることがあるので、待ったあとに見る
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return Err(refuse("a symbolic link"));
        }
        autoreleasepool(|_| {
            let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(text), meta.is_dir());
            let mut moved = None;
            NSFileManager::defaultManager()
                .trashItemAtURL_resultingItemURL_error(&url, Some(&mut moved))
                .map_err(|e| io::Error::other(format!("trash failed (code {})", e.code())))?;
            moved
                .and_then(|url| url.path())
                .map(|path| PathBuf::from(path.to_string()))
                .ok_or_else(|| io::Error::other("trashed, but the new place is unknown"))
        })
    }
}
