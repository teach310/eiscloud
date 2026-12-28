//! 控えの暗号。形は docs/design.md の「控えの暗号」にある。変えると、前の控えが開けなくなる
//!
//! 暗号そのものは chacha20poly1305 に任せ、ここでは、鍵の用途を分けることと、何に結び付けるかだけを決める。

use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{AeadInOut, KeyInit as _};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::db::{Outside, Real};

/// 部分ごとに増える量。乱数と、改ざんに気づく印
pub const EXTRA: u64 = (NONCE + TAG) as u64;
const NONCE: usize = 24;
const TAG: usize = 16;
/// 名前の長さ。短いものは、後ろを 0 で埋める
pub const NAME: usize = 16;

/// 人が写す文字。まぎらわしい I L O U を除いた 32 文字
const LETTERS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// 鍵の 32 バイトのあとに付ける、打ち間違いに気づくための印
const CHECK: usize = 3;

/// 人が写す鍵の文字を読めない理由
#[derive(Debug, PartialEq, Eq)]
pub enum BadKey {
    /// 文字の数が違うか、使わない文字がある
    Shape,
    /// 形は合っているが、印が合わない
    Typo,
}

/// 元の鍵。表示も、ログに書くこともできないように、Debug も Display も付けない
pub struct Key([u8; 32]);
impl Key {
    pub fn random() -> Key {
        let mut out = [0; 32];
        Real.random(&mut out);
        Key(out)
    }
    fn check(&self) -> [u8; CHECK] {
        let all = Sha256::new().chain_update("eiscloud backup key 1\n").chain_update(self.0).finalize();
        [all[0], all[1], all[2]]
    }
    /// 4文字ずつ区切った、56 文字
    pub fn text(&self) -> String {
        let bytes = [&self.0[..], &self.check()].concat();
        let mut out = String::new();
        for (n, five) in bytes.chunks(5).enumerate() {
            let bits = five.iter().fold(0u64, |all, b| all << 8 | u64::from(*b));
            for i in 0..8 {
                if i % 4 == 0 && n + i > 0 {
                    out.push('-');
                }
                out.push(char::from(LETTERS[(bits >> (35 - 5 * i) & 31) as usize]));
            }
        }
        out
    }
    /// 大文字と小文字、空白、区切り、O と 0、I と L と 1 の違いは、直して読む
    pub fn parse(text: &str) -> Result<Key, BadKey> {
        let mut values = Vec::new();
        for c in text.chars().filter(|c| !c.is_whitespace() && *c != '-') {
            let c = match c.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                c => c,
            };
            values.push(LETTERS.iter().position(|l| char::from(*l) == c).ok_or(BadKey::Shape)? as u64);
        }
        if values.len() != (32 + CHECK) / 5 * 8 {
            return Err(BadKey::Shape);
        }
        let bytes: Vec<u8> =
            values.chunks(8).flat_map(|eight| eight.iter().fold(0u64, |all, v| all << 5 | v).to_be_bytes().into_iter().skip(3)).collect();
        let (body, check) = bytes.split_at(32);
        let key = Key(body.try_into().map_err(|_| BadKey::Shape)?);
        if key.check() == check { Ok(key) } else { Err(BadKey::Typo) }
    }
}

/// 何の部分か。結び付ける情報になる
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mark = 1,
    List = 2,
    Database = 3,
    File = 4,
}
/// 部分を、何に結び付けるか。どれか1つでも違えば開けない
#[derive(Clone, Copy)]
pub struct Label {
    pub kind: Kind,
    pub name: [u8; NAME],
    /// 元の中身の、全体の大きさ
    pub size: u64,
    /// 元の中身のハッシュ。印と一覧では、どこにも書いていないので 0 にする
    pub hash: [u8; 32],
}
impl Label {
    /// 印と一覧。name が長すぎれば None
    pub fn plain(kind: Kind, name: &str, size: u64) -> Option<Label> {
        Some(Label { kind, name: padded(name)?, size, hash: [0; 32] })
    }
    /// どの項目も長さが決まっているので、違う組み合わせが同じ並びになることはない
    fn bytes(&self, n: u64) -> Vec<u8> {
        let mut out = b"eiscloud backup 1\n".to_vec();
        out.push(self.kind as u8);
        out.extend(self.name);
        out.extend(self.size.to_be_bytes());
        out.extend(self.hash);
        out.extend(n.to_be_bytes());
        out
    }
}
/// 名前の後ろを 0 で埋める。長すぎるか、0 を含めば None
pub fn padded(name: &str) -> Option<[u8; NAME]> {
    let mut out = [0; NAME];
    out.get_mut(..name.len()).filter(|_| !name.bytes().any(|b| b == 0))?.copy_from_slice(name.as_bytes());
    Some(out)
}

/// 元の鍵から作った、用途ごとの鍵
pub struct Keys {
    cipher: XChaCha20Poly1305,
    names: [u8; 32],
    /// 鍵の目印。どの鍵の控えかを見分けるだけで、鍵には戻せない
    pub id: [u8; 16],
}
fn mac(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC の鍵は、どの長さでもよい");
    parts.iter().for_each(|p| mac.update(p));
    mac.finalize().into_bytes().into()
}
fn first(bytes: [u8; 32]) -> [u8; 16] {
    let mut out = [0; 16];
    out.copy_from_slice(&bytes[..16]);
    out
}
impl Keys {
    pub fn new(key: &Key) -> Keys {
        // RFC 5869 の HKDF-Expand で、32 バイトを1回だけ取り出すのと同じ
        let derived = |what: &str| mac(&key.0, &[b"eiscloud backup 1 ", what.as_bytes(), &[1]]);
        Keys { cipher: XChaCha20Poly1305::new(&derived("seal").into()), names: derived("name"), id: first(derived("id")) }
    }
    /// 控えに置くときの名前。鍵を知らなければ、元の名前と結び付けられない
    pub fn hidden(&self, name: &[u8; NAME]) -> [u8; NAME] {
        first(mac(&self.names, &[name]))
    }
    /// 乱数、暗号文、印の順に並べる
    pub fn seal(&self, label: &Label, n: u64, bytes: &[u8]) -> Vec<u8> {
        let mut nonce = [0; NONCE];
        Real.random(&mut nonce);
        self.seal_with(nonce, &label.bytes(n), bytes)
    }
    fn seal_with(&self, nonce: [u8; NONCE], label: &[u8], bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(NONCE + bytes.len() + TAG);
        out.extend(nonce);
        out.extend(bytes);
        let tag = self.cipher.encrypt_inout_detached(&nonce.into(), label, (&mut out[NONCE..]).into());
        // 1つの部分は 256GB まで。4MB を超えることはない
        out.extend(tag.expect("部分が大きすぎる"));
        out
    }
    /// 書き換わったか、別の部分か、別の鍵なら None
    pub fn open(&self, label: &Label, n: u64, mut bytes: Vec<u8>) -> Option<Vec<u8>> {
        let tag: [u8; TAG] = bytes.split_off(bytes.len().checked_sub(TAG)?).try_into().ok()?;
        let nonce: [u8; NONCE] = bytes.get(..NONCE)?.try_into().ok()?;
        self.cipher.decrypt_inout_detached(&nonce.into(), &label.bytes(n), (&mut bytes[NONCE..]).into(), &tag.into()).ok()?;
        bytes.drain(..NONCE);
        Some(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::hex;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|n| u8::from_str_radix(&s[n..n + 2], 16).unwrap()).collect()
    }

    /// draft-irtf-cfrg-xchacha-03 の A.3.1
    #[test]
    fn 公開されている試験用の値と同じ() {
        let key: [u8; 32] = std::array::from_fn(|n| 0x80 + n as u8);
        let nonce: [u8; 24] = std::array::from_fn(|n| 0x40 + n as u8);
        let label = unhex("50515253c0c1c2c3c4c5c6c7");
        let text = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        let keys = Keys { cipher: XChaCha20Poly1305::new(&key.into()), names: [0; 32], id: [0; 16] };
        let want = "bd6d179d3e83d43b9576579493c0e939572a1700252bfaccbed2902c21396cbb\
                    731c7f1b0b4aa6440bf3a82f4eda7e39ae64c6708c54c216cb96b72e1213b452\
                    2f8c9ba40db5d945b11b69b982c1bb9e3f3fac2bc369488f76b2383565d3fff9\
                    21f9664c97637da9768812f615c68b13b52e\
                    c0875924c1c7987947deafd8780acf49";
        assert_eq!(hex(&keys.seal_with(nonce, &label, text)[24..]), want);
    }
    /// ここの値が変わると、前の控えが開けなくなる
    #[test]
    fn 鍵から作るものと_文字の形は変わらない() {
        let key = Key(std::array::from_fn(|n| n as u8));
        assert_eq!(key.text(), "000G-40R4-0M30-E209-185G-R38E-1W81-24GK-2GAH-C5RR-34D1-P70X-3RFT-XW8R");
        let keys = Keys::new(&key);
        assert_eq!(hex(&keys.names), "2f57932316552a273f47473d0febfed2fa4da24ffba0b94471ee0a42c83eceb4");
        assert_eq!(hex(&keys.id), "8e8708e6731e3fab4b695f503d2a21db");
        assert_eq!(hex(&keys.hidden(&[7; 16])), "859002a3fd6a3eaade3cf640b4cde18a");
        let label = Label { kind: Kind::File, name: [7; 16], size: 258, hash: [9; 32] };
        let bytes = format!("{}04{}0000000000000102{}0000000000000003", hex(b"eiscloud backup 1\n"), "07".repeat(16), "09".repeat(32));
        assert_eq!(hex(&label.bytes(3)), bytes);
        assert_eq!(
            hex(&keys.seal_with([5; 24], &label.bytes(3), b"abc")),
            "0505050505050505050505050505050505050505050505058183ab6b4f62caffedeea13c15a374cfc6f3e2"
        );
    }
    #[test]
    fn 打ち間違いに気づき_写し方の違いは直して読む() {
        for _ in 0..50 {
            let key = Key::random();
            let text = key.text();
            assert_eq!((text.len(), text.split('-').count()), (69, 14));
            let same = |t: &str| Key::parse(t).is_ok_and(|k| k.0 == key.0);
            assert!(
                same(&text)
                    && same(&text.to_lowercase())
                    && same(&text.replace('-', ""))
                    && same(&format!(" {}\n", text.replace('-', " ")))
            );
            assert!(same(&text.replace('0', "o").replace('1', "l")) && same(&text.replace('0', "O").replace('1', "I")));
            // 1文字違い
            for (n, c) in text.char_indices().filter(|(_, c)| *c != '-') {
                let other = if c == '7' { "8" } else { "7" };
                let mut typo = text.clone();
                typo.replace_range(n..=n, other);
                assert_eq!(Key::parse(&typo).err(), Some(BadKey::Typo));
            }
            assert_eq!(Key::parse(&text[1..]).err(), Some(BadKey::Shape));
            assert_eq!(Key::parse(&format!("{text}0")).err(), Some(BadKey::Shape));
            assert_eq!(Key::parse(&text.replacen(|c| c != '-', "U", 1)).err(), Some(BadKey::Shape));
        }
        for text in ["", "-", "あ"] {
            assert_eq!(Key::parse(text).err(), Some(BadKey::Shape));
        }
    }
    #[test]
    fn 結び付けたものが1つでも違えば_開けない() {
        let keys = Keys::new(&Key::random());
        let label = Label { kind: Kind::File, name: [7; 16], size: 3, hash: [9; 32] };
        let sealed = keys.seal(&label, 1, b"abc");
        assert_eq!(sealed.len() as u64, 3 + EXTRA);
        assert_eq!(keys.open(&label, 1, sealed.clone()).as_deref(), Some(&b"abc"[..]));
        for (other, n) in [
            (Label { kind: Kind::Database, ..label }, 1),
            (Label { name: [8; 16], ..label }, 1),
            (Label { size: 4, ..label }, 1),
            (Label { hash: [8; 32], ..label }, 1),
            (label, 2),
        ] {
            assert!(keys.open(&other, n, sealed.clone()).is_none());
        }
        assert!(Keys::new(&Key::random()).open(&label, 1, sealed.clone()).is_none());
        for n in 0..sealed.len() {
            assert!(keys.open(&label, 1, sealed[..n].to_vec()).is_none());
            let mut spoiled = sealed.clone();
            spoiled[n] ^= 1;
            assert!(keys.open(&label, 1, spoiled).is_none());
        }
        assert_ne!(keys.seal(&label, 1, b"abc"), sealed, "乱数は毎回違う");
        assert!(keys.open(&label, 1, keys.seal(&label, 1, b"")).is_some_and(|b| b.is_empty()));
        assert!(padded("20300101-000000").is_some() && padded("12345678901234567").is_none() && padded("a\0").is_none());
    }
}
