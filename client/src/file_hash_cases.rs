// ファイルのハッシュの見本。client と drive-disk の試験が、同じものを読む。
// 中身は、i 番目のバイトが `i % 251`（区切りごとに違う中身になるように）

/// 大きさと、そのハッシュ
pub const FILE_HASH_CASES: [(usize, &str); 5] = [
    (0, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
    (4 * 1024 * 1024 - 1, "dd74afc74a366cef8c8ff182d073722ad8a4b4d18d6f568713b42ab31f59a47a"),
    (4 * 1024 * 1024, "66807d6389335eba972c2a43e32eea16bdf934608348645f3c3bec7d2bcb03bf"),
    (4 * 1024 * 1024 + 1, "f9a9526d9553d77a1b2321c60707bed43a045944b9d9f8257672d34688ecc518"),
    (10 * 1024 * 1024, "7bd60f8d9ff3d8833a38ee7eb0c2e8b8d8c244825ed5fbf3ade32cf7218782c4"),
];

pub fn file_hash_content(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i % 251) as u8).collect()
}
