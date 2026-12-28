//! ゴミ箱への移動。

use std::io;
use std::path::Path;

/// Finder に頼む方法は、ほかのアプリを操作する許可の窓が出るので使わない
pub fn put(path: &Path) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    if !path.starts_with(crate::place::root()) || path == crate::place::root() {
        return Err(io::Error::other("試験用のフォルダの外なので、しない"));
    }
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut trash = trash::TrashContext::default();
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        trash.set_delete_method(DeleteMethod::NsFileManager);
    }
    trash.delete(path).map_err(io::Error::other)
}
