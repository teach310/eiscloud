//! 設定画面のための、読むだけの口。

use eisdrive::off::Off;
use eisdrive::ports::{Ask, Bin, Disk};
use eisdrive::state::{Rows, Server};
use eisdrive_store::Area;

use crate::{Engine, OffError, Remote};

/// 1つのまとまりの、いまの記録
pub struct Books {
    /// サーバーの姿
    pub server: Server,
    /// 控え。この端末のフォルダに置いてあるもの
    pub rows: Rows,
    pub off: Off,
}

impl<D: Disk, B: Bin, R: Remote, A: Ask> Engine<D, B, R, A> {
    /// 何も書かない。サーバーとの同期が終わっていなければ [`OffError::NotReady`]。
    /// オフの記録が読めなければエラー（「オフなし」にはしない）
    pub fn books(&mut self, area: Area) -> Result<Books, OffError> {
        let space = self.store.space(area);
        // 手元の記録を先に読む。同期がまだでも、読めないことは分かるように
        let (rows, off) = (space.rows()?, space.off()?);
        let server = self.remote.state(area)?.ok_or(OffError::NotReady)?;
        Ok(Books { server, rows, off })
    }
}
