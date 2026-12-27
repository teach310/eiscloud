//! JSON の読み書き。端末の側（JavaScript）の `JSON.parse` と `JSON.stringify` と、同じ結果になるようにする。
//!
//! 預かる中身は、JavaScript が読んで書き直した形で保存する。端末とサーバーで大きさや中身の見え方が食い違わないため。
//! 一般のライブラリと違うのは、次のところ。
//! - 数はすべて f64。`1e999` は null に、`-0` は 0 になる
//! - 片方だけのサロゲート（`"\ud800"`）を、そのまま持てる
//! - 同じキーが2つあれば、場所は先、値は後のものになる。`"10"` のような整数のキーは、先頭に小さい順で並ぶ
//!
//! 値の木は作らない。全体の形を先に調べ、あとは元の文字列の上を、要る所だけ読む。
//! 深い入れ子でも、スタックやメモリを使い切らない。

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write;

/// 形を調べ終えた、JSON の値1つ
#[derive(Clone, Copy)]
pub struct Raw<'a>(&'a str);

/// オブジェクトの中身。キーは読み終えた形（片方だけのサロゲートは U+FFFD）
pub struct Object<'a>(Vec<(Cow<'a, str>, Raw<'a>)>);

impl<'a> Object<'a> {
    /// 同じキーが2つあれば、後のもの。なければ None（JavaScript の undefined）
    pub fn get(&self, key: &str) -> Option<Raw<'a>> {
        self.0.iter().rev().find(|(k, _)| k == key).map(|(_, v)| *v)
    }
}

impl<'a> Raw<'a> {
    /// 全体が1つの正しい JSON なら、その値
    pub fn parse(text: &'a str) -> Option<Raw<'a>> {
        let b = text.as_bytes();
        is_valid(b).then(|| {
            let start = space(b, 0);
            Raw(&text[start..skip(b, start)])
        })
    }
    fn first(self) -> u8 {
        self.0.as_bytes()[0]
    }
    /// 書いてあるとおりの長さ
    pub fn size(self) -> usize {
        self.0.len()
    }
    pub fn is_null(self) -> bool {
        self.first() == b'n'
    }
    pub fn is_bool(self) -> bool {
        matches!(self.first(), b't' | b'f')
    }
    pub fn is_array(self) -> bool {
        self.first() == b'['
    }
    pub fn is_object(self) -> bool {
        self.first() == b'{'
    }
    /// 中身のない配列かオブジェクト
    pub fn is_empty(self) -> bool {
        let b = self.0.as_bytes();
        matches!(b[0], b'[' | b'{') && space(b, 1) == b.len() - 1
    }
    /// 数。大きすぎれば無限大になる
    pub fn number(self) -> Option<f64> {
        matches!(self.first(), b'-' | b'0'..=b'9').then(|| self.0.parse().unwrap_or(f64::NAN))
    }
    /// 文字列。片方だけのサロゲートは U+FFFD にする（JavaScript が UTF-8 にするときと同じ。文字数も変わらない）
    pub fn string(self) -> Option<Cow<'a, str>> {
        (self.first() == b'"').then(|| decode(&self.0[1..self.0.len() - 1]))
    }
    /// JavaScript の if で真になるか
    pub fn truthy(self) -> bool {
        match self.first() {
            b'n' | b'f' => false,
            b'"' => self.0.len() > 2,
            b'-' | b'0'..=b'9' => self.number().is_some_and(|n| n != 0.0),
            _ => true,
        }
    }
    pub fn object(self) -> Option<Object<'a>> {
        let b = self.0.as_bytes();
        if b[0] != b'{' {
            return None;
        }
        let mut out = Vec::new();
        let mut i = space(b, 1);
        while b[i] != b'}' {
            let end = skip(b, i);
            let start = space(b, space(b, end) + 1);
            let key = decode(&self.0[i + 1..end - 1]);
            i = skip(b, start);
            out.push((key, Raw(&self.0[start..i])));
            i = space(b, i);
            if b[i] == b',' {
                i = space(b, i + 1);
            }
        }
        Some(Object(out))
    }
    /// 配列の中身。max より多ければ None
    pub fn array(self, max: usize) -> Option<Vec<Raw<'a>>> {
        let b = self.0.as_bytes();
        if b[0] != b'[' {
            return None;
        }
        let mut out = Vec::new();
        let mut i = space(b, 1);
        while b[i] != b']' {
            if out.len() == max {
                return None;
            }
            let end = skip(b, i);
            out.push(Raw(&self.0[i..end]));
            i = space(b, end);
            if b[i] == b',' {
                i = space(b, i + 1);
            }
        }
        Some(out)
    }
    /// `JSON.stringify(JSON.parse(元の文字列))`。入れ子が depth 段より深ければ None
    pub fn rewrite(self, depth: usize) -> Option<String> {
        let mut out = String::with_capacity(self.0.len());
        let (_, shallow) = rewrite(self.0, 0, depth, &mut out);
        shallow.then_some(out)
    }
}

// ---- 形を調べる ----

fn space(b: &[u8], mut i: usize) -> usize {
    while matches!(b.get(i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        i += 1;
    }
    i
}

/// 入れ子は、呼び出しを重ねずに配列で数える
fn is_valid(b: &[u8]) -> bool {
    let mut open: Vec<u8> = Vec::new();
    let mut at = Some(space(b, 0));
    // 1周で、値を1つ読む
    while let Some(i) = at {
        let end = match b.get(i) {
            Some(b'{') => {
                let next = space(b, i + 1);
                if b.get(next) != Some(&b'}') {
                    open.push(b'{');
                    at = key(b, next);
                    continue;
                }
                Some(next + 1)
            }
            Some(b'[') => {
                let next = space(b, i + 1);
                if b.get(next) != Some(&b']') {
                    open.push(b'[');
                    at = Some(next);
                    continue;
                }
                Some(next + 1)
            }
            Some(b'"') => string(b, i),
            Some(b't') => word(b, i, b"true"),
            Some(b'f') => word(b, i, b"false"),
            Some(b'n') => word(b, i, b"null"),
            _ => number(b, i),
        };
        let Some(end) = end else { return false };
        let mut i = space(b, end);
        // 閉じるものを閉じて、次の値の始まりへ
        at = loop {
            match (open.last(), b.get(i)) {
                (None, _) => return i == b.len(),
                (Some(b'['), Some(b',')) => break Some(space(b, i + 1)),
                (Some(b'{'), Some(b',')) => break key(b, space(b, i + 1)),
                (Some(b'['), Some(b']')) | (Some(b'{'), Some(b'}')) => {
                    open.pop();
                    i = space(b, i + 1);
                }
                _ => return false,
            }
        };
    }
    false
}

/// キーと「:」を読み、値の始まりを返す
fn key(b: &[u8], i: usize) -> Option<usize> {
    if b.get(i) != Some(&b'"') {
        return None;
    }
    let i = space(b, string(b, i)?);
    (b.get(i) == Some(&b':')).then(|| space(b, i + 1))
}

fn word(b: &[u8], i: usize, w: &[u8]) -> Option<usize> {
    b[i..].starts_with(w).then_some(i + w.len())
}

fn string(b: &[u8], mut i: usize) -> Option<usize> {
    i += 1;
    loop {
        match *b.get(i)? {
            b'"' => return Some(i + 1),
            b'\\' => match *b.get(i + 1)? {
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => i += 2,
                b'u' if b.get(i + 2..i + 6)?.iter().all(u8::is_ascii_hexdigit) => i += 6,
                _ => return None,
            },
            0..0x20 => return None,
            _ => i += 1,
        }
    }
}

fn digits(b: &[u8], mut i: usize) -> Option<usize> {
    let start = i;
    while b.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    (i > start).then_some(i)
}

fn number(b: &[u8], mut i: usize) -> Option<usize> {
    if b.get(i) == Some(&b'-') {
        i += 1;
    }
    i = if b.get(i) == Some(&b'0') { i + 1 } else { digits(b, i)? };
    if b.get(i) == Some(&b'.') {
        i = digits(b, i + 1)?;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        i = digits(b, i)?;
    }
    Some(i)
}

// ---- 調べ終えたものを読む ----

/// 値1つの終わり
fn skip(b: &[u8], mut i: usize) -> usize {
    let mut depth = 0usize;
    loop {
        match b[i] {
            b'"' => {
                i += 1;
                while b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b']' | b'}' => {
                depth -= 1;
                i += 1;
            }
            b' ' | b'\t' | b'\n' | b'\r' | b',' | b':' => i += 1,
            _ => {
                while b.get(i).is_some_and(|c| matches!(c, b'+' | b'-' | b'.' | b'0'..=b'9' | b'a'..=b'z' | b'E')) {
                    i += 1;
                }
            }
        }
        if depth == 0 {
            return i;
        }
    }
}

/// 文字列の中の、1つのかたまり
enum Piece<'a> {
    Plain(&'a str),
    Char(char),
    /// 片方だけのサロゲート
    Lone(u16),
}

fn pieces(inner: &str) -> impl Iterator<Item = Piece<'_>> {
    let b = inner.as_bytes();
    let unit = move |i: usize| u16::from_str_radix(&inner[i + 2..i + 6], 16).unwrap_or(0);
    let mut i = 0;
    std::iter::from_fn(move || {
        let start = i;
        while i < b.len() && b[i] != b'\\' {
            i += 1;
        }
        if i > start {
            return Some(Piece::Plain(&inner[start..i]));
        }
        let kind = *b.get(i + 1)?;
        if kind != b'u' {
            i += 2;
            return Some(Piece::Char(match kind {
                b'b' => '\u{8}',
                b'f' => '\u{c}',
                b'n' => '\n',
                b'r' => '\r',
                b't' => '\t',
                other => char::from(other),
            }));
        }
        let first = unit(i);
        i += 6;
        if let Some(c) = char::from_u32(first.into()) {
            return Some(Piece::Char(c));
        }
        // 上位と下位が続いていれば、1文字
        if first < 0xdc00 && b.get(i) == Some(&b'\\') && b.get(i + 1) == Some(&b'u') {
            let second = unit(i);
            if let Some(Ok(c)) = char::decode_utf16([first, second]).next() {
                i += 6;
                return Some(Piece::Char(c));
            }
        }
        Some(Piece::Lone(first))
    })
}

fn decode(inner: &str) -> Cow<'_, str> {
    if !inner.contains('\\') {
        return Cow::Borrowed(inner);
    }
    let mut out = String::with_capacity(inner.len());
    for p in pieces(inner) {
        match p {
            Piece::Plain(s) => out.push_str(s),
            Piece::Char(c) => out.push(c),
            Piece::Lone(_) => out.push('\u{fffd}'),
        }
    }
    Cow::Owned(out)
}

// ---- 書く ----

fn push_char(out: &mut String, c: char) {
    match c {
        '"' => out.push_str("\\\""),
        '\\' => out.push_str("\\\\"),
        '\u{8}' => out.push_str("\\b"),
        '\u{c}' => out.push_str("\\f"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        c if c < ' ' => push_unit(out, c as u16),
        c => out.push(c),
    }
}
fn push_unit(out: &mut String, unit: u16) {
    let _ = write!(out, "\\u{unit:04x}");
}

/// 文字列を、引用符とエスケープを付けて足す
pub fn push_string(out: &mut String, s: &str) {
    out.push('"');
    if s.bytes().any(|b| b < b' ' || b == b'"' || b == b'\\') {
        s.chars().for_each(|c| push_char(out, c));
    } else {
        out.push_str(s);
    }
    out.push('"');
}

/// JavaScript の `String(n)`
pub fn push_number(out: &mut String, n: f64) {
    if !n.is_finite() {
        out.push_str("null");
        return;
    }
    if n == 0.0 {
        out.push('0');
        return;
    }
    if n < 0.0 {
        out.push('-');
    }
    // 元に戻せる、いちばん短い数字の並びと、桁の位置
    let mut shortest = format!("{:e}", n.abs());
    // いちばん短い並びが2つあり、元の数から同じだけ離れているとき、JavaScript は最後の桁が偶数のほうを書く。
    // 上の書き方は大きいほうを選ぶが、桁数を決めて書かせると偶数のほうになる
    let after_dot = shortest.split_once('e').map_or(0, |(m, _)| m.len().saturating_sub(2));
    let even = format!("{:.*e}", after_dot, n.abs());
    if even != shortest && even.parse() == Ok(n.abs()) {
        shortest = even;
    }
    let (mantissa, exponent) = shortest.split_once('e').unwrap_or((&shortest, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let len = i32::try_from(digits.len()).unwrap_or(0);
    let point = exponent.parse::<i32>().unwrap_or(0) + 1;
    let zeros = |n: i32| "0".repeat(usize::try_from(n).unwrap_or(0));
    if len <= point && point <= 21 {
        out.push_str(&digits);
        out.push_str(&zeros(point - len));
    } else if 0 < point && point <= 21 {
        let (whole, part) = digits.split_at(usize::try_from(point).unwrap_or(0));
        let _ = write!(out, "{whole}.{part}");
    } else if -6 < point && point <= 0 {
        let _ = write!(out, "0.{}{digits}", zeros(-point));
    } else {
        let (whole, part) = digits.split_at(1);
        let dot = if part.is_empty() { "" } else { "." };
        let _ = write!(out, "{whole}{dot}{part}e{:+}", point - 1);
    }
}

/// i から始まる値を out に足す。返すのは、値の終わりと、left 段までに収まっていたか。
/// 呼び出しが重なるのは left 段まで。それより深い所は、読み飛ばす
fn rewrite(text: &str, i: usize, left: usize, out: &mut String) -> (usize, bool) {
    let b = text.as_bytes();
    let end = match b[i] {
        b'"' => {
            let end = skip(b, i);
            let inner = &text[i + 1..end - 1];
            if inner.contains('\\') {
                out.push('"');
                for p in pieces(inner) {
                    match p {
                        Piece::Plain(s) => out.push_str(s),
                        Piece::Char(c) => push_char(out, c),
                        Piece::Lone(unit) => push_unit(out, unit),
                    }
                }
                out.push('"');
            } else {
                out.push_str(&text[i..end]);
            }
            end
        }
        b'[' | b'{' if left == 0 => return (skip(b, i), false),
        b'[' => return rewrite_array(text, i, left, out),
        b'{' => return rewrite_object(text, i, left, out),
        b'-' | b'0'..=b'9' => {
            let end = skip(b, i);
            let raw = &text[i..end];
            // 15 桁までの整数は、そのままの形で同じ
            if raw.len() <= 15 && raw != "-0" && raw.bytes().all(|c| c.is_ascii_digit() || c == b'-') {
                out.push_str(raw);
            } else {
                push_number(out, raw.parse().unwrap_or(f64::NAN));
            }
            end
        }
        _ => {
            let end = skip(b, i);
            out.push_str(&text[i..end]);
            end
        }
    };
    (end, true)
}

fn rewrite_array(text: &str, i: usize, left: usize, out: &mut String) -> (usize, bool) {
    let b = text.as_bytes();
    let mut shallow = true;
    let mut i = space(b, i + 1);
    out.push('[');
    while b[i] != b']' {
        let (end, ok) = rewrite(text, i, left - 1, out);
        shallow &= ok;
        i = space(b, end);
        if b[i] == b',' {
            out.push(',');
            i = space(b, i + 1);
        }
    }
    out.push(']');
    (i + 1, shallow)
}

/// out の中での、キーと値の場所
struct Member {
    key: std::ops::Range<usize>,
    value: std::ops::Range<usize>,
    shallow: bool,
}

fn rewrite_object(text: &str, i: usize, left: usize, out: &mut String) -> (usize, bool) {
    let b = text.as_bytes();
    let start = out.len();
    let mut members: Vec<Member> = Vec::new();
    let mut i = space(b, i + 1);
    out.push('{');
    while b[i] != b'}' {
        let from = out.len();
        let (end, _) = rewrite(text, i, 0, out);
        let key = from..out.len();
        out.push(':');
        let from = out.len();
        let (end, shallow) = rewrite(text, space(b, space(b, end) + 1), left - 1, out);
        members.push(Member { key, value: from..out.len(), shallow });
        i = space(b, end);
        if b[i] == b',' {
            out.push(',');
            i = space(b, i + 1);
        }
    }
    out.push('}');
    if let Some(order) = reorder(out, &members) {
        let mut fixed = String::with_capacity(out.len() - start);
        let mut shallow = true;
        for (n, (key, value)) in order.into_iter().enumerate() {
            fixed.push(if n == 0 { '{' } else { ',' });
            fixed.push_str(&out[members[key].key.clone()]);
            fixed.push(':');
            fixed.push_str(&out[members[value].value.clone()]);
            shallow &= members[value].shallow;
        }
        fixed.push('}');
        out.truncate(start);
        out.push_str(&fixed);
        return (i + 1, shallow);
    }
    (i + 1, members.iter().all(|m| m.shallow))
}

/// 同じキーや整数のキーがあって並べ替えが要るなら、（キーの番号、値の番号）を正しい順で返す
fn reorder(out: &str, members: &[Member]) -> Option<Vec<(usize, usize)>> {
    let index = |m: &Member| array_index(&out[m.key.start + 1..m.key.end - 1]);
    let any_index = members.iter().any(|m| index(m).is_some());
    let mut order: Vec<(usize, usize)> = Vec::with_capacity(members.len());
    if members.len() <= 16 {
        for (n, m) in members.iter().enumerate() {
            match order.iter_mut().find(|(k, _)| out[members[*k].key.clone()] == out[m.key.clone()]) {
                Some(slot) => slot.1 = n,
                None => order.push((n, n)),
            }
        }
    } else {
        let mut known: HashMap<&str, usize> = HashMap::with_capacity(members.len());
        for (n, m) in members.iter().enumerate() {
            let at = *known.entry(&out[m.key.clone()]).or_insert(order.len());
            match order.get_mut(at) {
                Some(slot) => slot.1 = n,
                None => order.push((n, n)),
            }
        }
    }
    if !any_index && order.len() == members.len() {
        return None;
    }
    // 整数のキーは小さい順に前へ。ほかは、書かれた順のまま（並べ替えは安定している）
    order.sort_by_key(|(k, _)| index(&members[*k]).map_or(u64::MAX, u64::from));
    Some(order)
}

/// 配列の番号になるキー（0 から 2^32-2 までの、余計な 0 のない整数）
fn array_index(key: &str) -> Option<u32> {
    let plain = key.bytes().all(|c| c.is_ascii_digit()) && (key == "0" || !key.starts_with('0'));
    if plain { key.parse().ok().filter(|n| *n != u32::MAX) } else { None }
}

// ---- 文字の数え方 ----

/// JavaScript の `s.length`
pub fn length(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}
/// JavaScript の `\s` と `trim()` が空白とみなす文字
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
            | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewritten(s: &str) -> Option<String> {
        Raw::parse(s).and_then(|v| v.rewrite(100))
    }

    #[test]
    fn javascript_と同じ形に書き直す() {
        for (from, to) in [
            (r#" { "b" : 1 , "a" : [ true , null ] } "#, r#"{"b":1,"a":[true,null]}"#),
            (r#"{"a":1,"b":2,"a":3}"#, r#"{"a":3,"b":2}"#),
            (
                r#"{"b":1,"10":1,"9":2,"01":3,"4294967295":4,"4294967294":5}"#,
                r#"{"9":2,"10":1,"4294967294":5,"b":1,"01":3,"4294967295":4}"#,
            ),
            ("-0", "0"),
            ("1e999", "null"),
            ("1e21", "1e+21"),
            ("123456789012345678901", "123456789012345680000"),
            ("0.000001", "0.000001"),
            ("1.5e-7", "1.5e-7"),
            ("5e-324", "5e-324"),
            ("729456352558012.25", "729456352558012.2"),
            ("729456352558012.75", "729456352558012.8"),
            (r#""\ud83d\ude00\ud800\/\u0001""#, "\"😀\\ud800/\\u0001\""),
        ] {
            assert_eq!(rewritten(from).as_deref(), Some(to), "{from}");
        }
    }

    #[test]
    fn 正しくないものを断る() {
        for s in [
            "",
            " ",
            "{",
            "[1,]",
            "{\"a\":1,}",
            "01",
            "1.",
            ".5",
            "+1",
            "1e",
            "tru",
            "\"\u{1}\"",
            "\"\\x\"",
            "\"\\u12g4\"",
            "1 2",
            "[1}",
            "\u{feff}1",
            "{a:1}",
            "\"a",
            "-",
            "]",
        ] {
            assert!(Raw::parse(s).is_none(), "{s:?}");
        }
    }

    #[test]
    fn 深い入れ子でも落ちない() {
        let nest = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(rewritten(&nest(100)).is_some());
        assert!(rewritten(&nest(101)).is_none());
        assert!(rewritten(&nest(1_000_000)).is_none());
        // 後のもので上書きされる値は、深くてもよい
        assert_eq!(rewritten(&format!(r#"{{"a":{},"a":1}}"#, nest(200))).as_deref(), Some(r#"{"a":1}"#));
        assert!(Raw::parse(&"[".repeat(1_000_000)).is_none());
    }
}
