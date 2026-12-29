//! 中身のハッシュが、サーバーと `client/` の形であること。同じ見本を `client/tests/file_hash.rs` も読む

#[path = "../../client/src/file_hash_cases.rs"]
mod cases;
mod common;

use cases::*;
use common::*;
use eisdrive::ports::{Disk, Part};
use eisdrive_disk::local::own;
use std::fs;
use std::path::Path;

#[test]
fn hashes_match_the_client() {
    let world = World::new();
    let disk = world.disk();
    for (n, (size, want)) in FILE_HASH_CASES.into_iter().enumerate() {
        let content = file_hash_content(size);
        fs::write(world.folder.join("a.bin"), &content).unwrap();
        let hex = |hash: eisdrive::Hash| hash.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let (read, _) = disk.hash(Path::new("a.bin")).unwrap().unwrap();
        assert_eq!(hex(read), want, "読む {size}");
        let (written, stat) = disk.create(&own(Part::New, &n.to_string()), &mut &content[..], 0, false).unwrap();
        assert_eq!((hex(written).as_str(), stat.size), (want, size as u64), "書く {size}");
    }
}
