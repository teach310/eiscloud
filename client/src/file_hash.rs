//! ファイルのハッシュの決め方。client と、eisdrive のフォルダに書く所（`drive-disk/`）が、同じファイルを読む。
//! 上限は `server/src/protocol.rs` のもの

use sha2::{Digest, Sha256};

use crate::protocol::PART_BYTES;

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn root(hashes: &[String]) -> String {
    hex(&Sha256::digest(hashes.concat()))
}
/// ファイルのハッシュ。4MB ごとの SHA-256（16進）をつなげた文字の SHA-256 で、ふつうの SHA-256 とは違う。サーバーに預けるファイルの hash と比べられる
#[derive(Clone)]
pub struct FileHash {
    part: u64,
    size: u64,
    now: Sha256,
    done: Vec<String>,
}
impl Default for FileHash {
    fn default() -> FileHash {
        FileHash::with_part(PART_BYTES.unsigned_abs())
    }
}
impl FileHash {
    pub fn new() -> FileHash {
        FileHash::default()
    }
    pub(crate) fn with_part(part: u64) -> FileHash {
        FileHash { part, size: 0, now: Sha256::new(), done: Vec::new() }
    }
    pub fn update(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let left = self.part - self.size % self.part;
            let (now, rest) = bytes.split_at(usize::try_from(left).unwrap_or(usize::MAX).min(bytes.len()));
            self.now.update(now);
            self.size += now.len() as u64;
            if self.size.is_multiple_of(self.part) {
                self.done.push(hex(&self.now.finalize_reset()));
            }
            bytes = rest;
        }
    }
    /// 大きさとハッシュ
    pub fn finish(self) -> (u64, String) {
        (self.size, self.root())
    }
    pub(crate) fn size(&self) -> u64 {
        self.size
    }
    /// 部分ごとのハッシュ。最後は短くてもよい
    pub(crate) fn parts(&self) -> Vec<String> {
        let mut all = self.done.clone();
        if !self.size.is_multiple_of(self.part) {
            all.push(hex(&self.now.clone().finalize()));
        }
        all
    }
    pub(crate) fn root(&self) -> String {
        root(&self.parts())
    }
    /// [`FileHash::finish`] の、16進にする前の 32 バイト。使うのは `drive-disk/` だけ
    #[allow(dead_code)]
    pub(crate) fn digest(&self) -> [u8; 32] {
        Sha256::digest(self.parts().concat()).into()
    }
}
