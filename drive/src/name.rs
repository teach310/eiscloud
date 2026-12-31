//! 名前の決まり。文字だけの計算で、ディスクには触らない。
//!
//! 表は `names/` のファイルにあり、TypeScript 版でも同じものを使う。答えの例は `names/cases.json`。

use crate::json::Raw;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Os {
    Mac,
    Windows,
    Linux,
}

struct Rules {
    ignore: HashSet<String>,
    ignore_start: Vec<String>,
    replace: HashMap<char, char>,
    end: HashMap<char, char>,
    reserved: HashSet<String>,
}

/// 大文字小文字の違いをなくす表。`build.rs` が `names/fold.txt` から作る。左の文字の順。右の余りは `\0`
static FOLD: &[(char, [char; 3])] = include!(concat!(env!("OUT_DIR"), "/fold.rs"));

static RULES: LazyLock<Rules> = LazyLock::new(|| read_rules(include_str!("../names/rules.json")).expect("names/ の表が読めない"));

fn read_rules(rules: &str) -> Option<Rules> {
    let all = Raw::parse(rules)?.object()?;
    let list = |raw: Option<Raw>| -> Option<Vec<String>> { raw?.array(1000)?.iter().map(|r| Some(r.string()?.into_owned())).collect() };
    let windows = all.get("windows")?.object()?;
    let chars = |raw: Option<Raw>, from: &str| -> Option<HashMap<char, char>> {
        let map = raw?.object()?;
        from.chars().map(|c| Some((c, map.get(&c.to_string())?.string()?.chars().next()?))).collect()
    };
    Some(Rules {
        ignore: list(all.get("ignore"))?.into_iter().collect(),
        ignore_start: list(all.get("ignoreStart"))?,
        replace: chars(windows.get("replace"), "<>:\"/\\|?*")?,
        end: chars(windows.get("end"), ". ")?,
        reserved: list(windows.get("reserved"))?.into_iter().collect(),
    })
}

/// NFC で別の字に替わる、漢字の互換文字。人の名前に使うので、そのまま残す
fn kept(c: char) -> bool {
    matches!(c, '\u{f900}'..='\u{faff}' | '\u{2f800}'..='\u{2fa1f}')
}

/// サーバーに書く形。濁点などの表し方をそろえる。漢字の互換文字は替えない
pub fn normal(name: &str) -> String {
    if name.is_ascii() {
        return name.into();
    }
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(at) = rest.find(kept) {
        out.extend(rest[..at].nfc());
        let c = rest[at..].chars().next().expect("見つけた字");
        out.push(c);
        rest = &rest[at + c.len_utf8()..];
    }
    out.extend(rest.nfc());
    out
}

fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.nfd() {
        match FOLD.binary_search_by_key(&c, |row| row.0) {
            Ok(at) => out.extend(FOLD[at].1.iter().take_while(|&&c| c != '\0')),
            Err(_) => out.push(c),
        }
    }
    out
}

/// 同じ名前とみなす形。同じフォルダの中で、これが同じになる2つは置けない。どの OS でも同じ答えにする
pub fn key(name: &str) -> String {
    let safe = windows(name);
    if safe.is_ascii() {
        return safe.to_ascii_lowercase();
    }
    fold(&safe).nfc().collect()
}

/// OS やアプリが作るもの。送らないし、サーバーにあっても置かない
pub fn ignored(name: &str) -> bool {
    let name = normal(name);
    RULES.ignore.contains(&name)
        || RULES.ignore_start.iter().any(|s| name.starts_with(s.as_str()))
        || matches!(key(&name).as_str(), ".ds_store" | "thumbs.db" | "desktop.ini" | ".eisdrive")
}

/// 最後の点の前と、点から後ろ。先頭の点は、拡張子の始まりとみなさない
pub fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 && name.len() - at <= 17 && at + 1 < name.len() => name.split_at(at),
        _ => (name, ""),
    }
}

/// Windows で使える形
fn windows(name: &str) -> String {
    let r = &*RULES;
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '\0'..='\u{1f}' => char::from_u32(0x2400 + c as u32).unwrap_or('_'),
            _ => r.replace.get(&c).copied().unwrap_or(c),
        })
        .collect();
    if let Some(to) = out.chars().last().and_then(|c| r.end.get(&c)) {
        out.pop();
        out.push(*to);
    }
    let stem = out.split('.').next().unwrap_or("").trim_end_matches(' ');
    if r.reserved.contains(&stem.to_lowercase()) {
        out.insert(stem.len(), '_');
    }
    if out.is_empty() { "_".into() } else { out }
}

/// その OS のディスクで使う名前。使える名前なら、そのまま。長すぎれば縮め、`id` の一部を付けて、ほかと重ならないようにする
pub fn on_disk(name: &str, os: Os, id: &str) -> String {
    let safe = match os {
        Os::Windows => windows(name),
        _ => match name {
            "" => "_".into(),
            "." => "．".into(),
            ".." => "．．".into(),
            // 替える字がなければ、写しは1回
            _ if !name.contains(['/', '\0']) => name.into(),
            _ => name.replace('/', "／").replace('\0', "␀"),
        },
    };
    if fits(&safe, os) {
        return safe;
    }
    let mark: String = id.chars().take(8).collect();
    let (stem, ext) = split(&safe);
    // 縮めた終わりが空白や点になっても、印が続くので、使えない名前にはならない
    shorten(stem, &format!("~{mark}{ext}"), os)
}

/// 名前1つの長さの上限に入るか
pub fn fits(name: &str, os: Os) -> bool {
    match os {
        Os::Windows => name.encode_utf16().count() <= 255,
        _ => name.len() <= 255,
    }
}

/// 終わりに `tail` を付ける。長すぎれば、前のほうを縮める
fn shorten(stem: &str, tail: &str, os: Os) -> String {
    let mut stem = stem;
    loop {
        let all = format!("{stem}{tail}");
        let Some((at, _)) = stem.char_indices().last().filter(|_| !fits(&all, os)) else { return all };
        stem = &stem[..at];
    }
}

/// `名前 (2).txt`。`taken` に入っていない、いちばん小さい数にする
pub fn numbered(name: &str, taken: impl Fn(&str) -> bool) -> String {
    numbered_from(name, &mut 2, taken)
}
/// `next` から探し、次に見る数を入れる。同じ名前が何千も並んでも、毎回はじめから数えない
pub fn numbered_from(name: &str, next: &mut u32, taken: impl Fn(&str) -> bool) -> String {
    let (stem, ext) = split(name);
    loop {
        let new = shorten(stem, &format!(" ({next}){ext}"), Os::Linux);
        *next += 1;
        if !taken(&key(&new)) {
            return new;
        }
    }
}

/// [`numbered`] で付けた形なら、番号を外した名前。`資料 (2).txt` → `資料.txt`
pub fn unnumbered(name: &str) -> Option<String> {
    let (stem, ext) = split(name);
    let (stem, number) = stem.strip_suffix(')')?.rsplit_once(" (")?;
    let ours = !number.starts_with('0') && number.parse::<u32>().is_ok_and(|n| n >= 2);
    ours.then(|| format!("{stem}{ext}"))
}

/// 両方で直したとき、フォルダのほうに付ける名前。`資料（12-29 14.03 の変更）.txt`。
/// `local_ms` は、名前を付ける端末の時計とタイムゾーンでの時刻。付けた名前は件の名前になり、ほかの端末は付け直さない
pub fn conflict(name: &str, local_ms: i64, taken: impl Fn(&str) -> bool) -> String {
    let (stem, ext) = split(name);
    let (month, day) = month_day(local_ms.div_euclid(86_400_000));
    let minute = local_ms.rem_euclid(86_400_000) / 60_000;
    let tail = format!("（{month:02}-{day:02} {:02}.{:02} の変更）{ext}", minute / 60, minute % 60);
    let made = shorten(stem, &tail, Os::Linux);
    if taken(&key(&made)) { numbered(&made, taken) } else { made }
}

/// 1970-01-01 からの日数を、月と日に
fn month_day(days: i64) -> (i64, i64) {
    let era_day = (days + 719_468).rem_euclid(146_097);
    let year = (era_day - era_day / 1460 + era_day / 36_524 - era_day / 146_096) / 365;
    let of_year = era_day - (365 * year + year / 4 - year / 100);
    let shifted = (5 * of_year + 2) / 153;
    (if shifted < 10 { shifted + 3 } else { shifted - 9 }, of_year - (153 * shifted + 2) / 5 + 1)
}

#[cfg(test)]
mod tests {
    use super::FOLD;

    /// `build.rs` が作った表は、`names/fold.txt` の行と、数も中身も同じ
    #[test]
    fn fold_table_matches_the_file() {
        let hex = |s: &str| char::from_u32(u32::from_str_radix(s, 16).unwrap()).unwrap();
        let lines: Vec<&str> = include_str!("../names/fold.txt").lines().filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
        assert_eq!(FOLD.len(), lines.len());
        for line in lines {
            let mut all = line.split(' ').map(hex);
            let from = all.next().unwrap();
            let at = FOLD.binary_search_by_key(&from, |row| row.0).unwrap_or_else(|_| panic!("表にない行：{line}"));
            let to: Vec<char> = FOLD[at].1.iter().copied().take_while(|&c| c != '\0').collect();
            assert_eq!(to, all.collect::<Vec<_>>(), "{line}");
        }
    }
}
