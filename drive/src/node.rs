//! 件の形。フォルダとファイルを、データの部屋の1件としてどう書くか。

use crate::json::{Object, Raw, push_number, push_string};
use crate::protocol::{MAX_SAFE, is_item_id};
use crate::{Hash, Id};

/// いまの形の版。項目を足すときも上げる。知らない版の件は、触らず、置かず、消しもしない
pub const FORM: f64 = 1.0;
/// 前の中身を、いくつまで覚えるか
pub const PAST: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub enum Kind {
    Dir,
    File,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Node {
    pub kind: Kind,
    /// [`crate::name::normal`] を通した、本当の名前
    pub name: String,
    /// 入っているフォルダ。いちばん上なら None
    pub parent: Option<Id>,
    /// 場所の番号。名前か、入っているフォルダを変えるたびに増やす
    pub place: i64,
    /// 中身の番号。中身を変えるたびに増やす
    pub content: i64,
    /// 前の中身の印（[`mark`]）。新しい順に [`PAST`] 個まで（[`next_past`]）。
    /// 番号だけでは、続けて2回直したものと、別の端末が知らずに直したものを、区別できない
    pub past: Vec<String>,
    /// はじめて足した時刻。同じ名前になったら、早いほうが名前を持つ
    pub made: i64,
    pub mtime: i64,
    pub exec: bool,
}

/// 中身の印。ハッシュの先頭
pub fn mark(hash: &Hash) -> String {
    hex(&hash[..4])
}

/// 2桁ずつの16進数
pub(crate) fn hex(bytes: &[u8]) -> String {
    let digit = |n: u8| char::from(b"0123456789abcdef"[usize::from(n)]);
    let mut out = String::with_capacity(bytes.len() * 2);
    out.extend(bytes.iter().flat_map(|&b| [digit(b >> 4), digit(b & 15)]));
    out
}

/// 知らない版か、壊れていれば None
pub fn read(data: &str) -> Option<Node> {
    let o = Raw::parse(data)?.object()?;
    if o.get("v")?.number()? != FORM {
        return None;
    }
    let text = |key| Some(o.get(key)?.string()?.into_owned());
    let kind = match o.get("k")?.string()?.as_ref() {
        "d" => Kind::Dir,
        "f" => Kind::File,
        _ => return None,
    };
    let parent = match o.get("in") {
        None => None,
        Some(_) => Some(text("in").filter(|id| is_item_id(id))?),
    };
    let mut node = Node {
        kind,
        name: text("n")?,
        parent,
        place: whole(&o, "p")?,
        content: 0,
        past: Vec::new(),
        made: whole(&o, "made")?,
        mtime: 0,
        exec: false,
    };
    if kind == Kind::File {
        node.content = whole(&o, "c")?;
        node.mtime = whole(&o, "m")?;
        node.exec = o.get("x").is_some_and(|x| x.truthy());
        node.past = o.get("o")?.array(PAST)?.iter().map(|m| Some(m.string()?.into_owned())).collect::<Option<_>>()?;
    }
    Some(node)
}

fn whole(o: &Object, key: &str) -> Option<i64> {
    let n = o.get(key)?.number()?;
    (n.fract() == 0.0 && n.abs() <= MAX_SAFE as f64).then_some(n as i64)
}

/// 同じ件は、どの端末が書いても同じ文字列になる
pub fn write(node: &Node) -> String {
    let mut out = String::from("{\"v\":1,\"k\":");
    out.push_str(if node.kind == Kind::Dir { "\"d\"" } else { "\"f\"" });
    let number = |out: &mut String, key: &str, n: i64| {
        out.push_str(key);
        push_number(out, n as f64);
    };
    out.push_str(",\"n\":");
    push_string(&mut out, &node.name);
    if let Some(parent) = &node.parent {
        out.push_str(",\"in\":");
        push_string(&mut out, parent);
    }
    number(&mut out, ",\"p\":", node.place);
    number(&mut out, ",\"made\":", node.made);
    if node.kind == Kind::File {
        number(&mut out, ",\"c\":", node.content);
        number(&mut out, ",\"m\":", node.mtime);
        if node.exec {
            out.push_str(",\"x\":true");
        }
        out.push_str(",\"o\":[");
        for (i, m) in node.past.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_string(&mut out, m);
        }
        out.push(']');
    }
    out.push('}');
    out
}

/// 2つの中身の、前後
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Order {
    Same,
    /// 相手は、こちらを直したもの
    Newer,
    /// 相手は、こちらより前のもの
    Older,
    /// 互いに知らずに直した
    Apart,
    /// 間が空きすぎて、分からない
    Unknown,
}

/// 中身1つの、順番を決めるもの
#[derive(Clone, Copy)]
pub struct Turn<'a> {
    pub hash: &'a Hash,
    pub content: i64,
    pub past: &'a [String],
}

/// `mine` から見た `other`
pub fn order(mine: Turn, other: Turn) -> Order {
    if mine.hash == other.hash {
        return Order::Same;
    }
    if came_from(other, mine) {
        Order::Newer
    } else if came_from(mine, other) {
        Order::Older
    } else if mine.past.iter().any(|m| other.past.contains(m)) {
        // 同じ中身から分かれている。印が埋まっていても、分からなくはない
        Order::Apart
    } else if mine.past.len().max(other.past.len()) >= PAST {
        Order::Unknown
    } else {
        Order::Apart
    }
}

/// `new` は、`old` を直したものか。直すたびに番号は1つ以上増えるので、印が何番目にあるかで、そのときの番号の上限が決まる。
/// 印だけで決めると、昔の中身をもう一度使ったものを、昔のものと取り違える
fn came_from(new: Turn, old: Turn) -> bool {
    let want = mark(old.hash);
    new.past.iter().zip(1..).any(|(m, back)| *m == want && old.content <= new.content - back)
}

/// 前の中身を直したときの、次の `past`。`again` は、前の中身と、その1つ前の中身の両方を、この端末で直したか。
///
/// いっぱいになったら、続けて直した自分の分から捨て、ほかの端末が直した中身の印を残す。続けて何回保存しても、
/// その前に直した端末は、自分の中身を見たうえで直されたと分かり、いらない写しを作らない。
/// 間を抜いても、何番目にあるかから出る番号の上限は、ゆるくなるだけで、間違いにはならない
pub fn next_past(before: Turn, again: bool) -> Vec<String> {
    let mut past = vec![mark(before.hash)];
    past.extend(before.past.iter().cloned());
    if past.len() > PAST {
        past.remove(if again { 1 } else { PAST });
    }
    past
}
