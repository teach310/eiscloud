//! 鍵と印に使う、ハッシュと署名と、その書き表し方

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 最後の = を付けない base64url
pub fn base64url(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let n = part.iter().fold(0usize, |n, b| n << 8 | usize::from(*b)) << (8 * (3 - part.len()));
        for i in 0..=part.len() {
            out.push(char::from(LETTERS[n >> (18 - 6 * i) & 63]));
        }
    }
    out
}

pub fn sha256(s: &str) -> String {
    hex(&Sha256::digest(s.as_bytes()))
}

pub fn sign(secret: &str, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC の鍵は、どの長さでもよい");
    mac.update(body.as_bytes());
    base64url(&mac.finalize().into_bytes())
}

/// サーバーの目印。登録していない相手にも見せてよい。鍵には戻せない
pub fn server_id(secret: &str) -> String {
    sha256(&format!("eiscloud server {secret}"))[..32].into()
}

/// 人の ID。知っていても、秘密には戻せない。128 ビット
pub fn person_id(secret: &str) -> String {
    sha256(&format!("eiscloud person {secret}"))[..32].into()
}

/// どこまで同じかが、かかる時間に出ない比べ方
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && std::hint::black_box(a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y))) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 知られた値と同じ() {
        for (from, to) in [("", ""), ("f", "Zg"), ("fo", "Zm8"), ("foo", "Zm9v"), ("\u{3ff}\u{3ff}", "z7_Pvw")] {
            assert_eq!(base64url(from.as_bytes()), to);
        }
        assert_eq!(sha256("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(sign("Jefe", "what do ya want for nothing?"), "W9zBRr9gdU5qBCQmCJV1x1oAPwidJzmDnexYuWTsOEM");
        assert!(same("ab", "ab") && !same("ab", "ac") && !same("ab", "abc"));
    }
}
