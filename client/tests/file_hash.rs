//! ハッシュの見本。同じ見本を `drive-disk/tests/hash.rs` も読む

#[path = "../src/file_hash_cases.rs"]
mod cases;

use cases::*;

#[test]
fn file_hash_matches_the_cases() {
    for (size, want) in FILE_HASH_CASES {
        let (got, hash) = eiscloud_client::file_hash(&file_hash_content(size)[..]).unwrap();
        assert_eq!((got, hash.as_str()), (size as u64, want), "{size}");
    }
}
