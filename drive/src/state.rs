//! 比べる3つの姿の形。

use crate::consent::Consent;
use crate::node::{Kind, Node, Turn};
use crate::{Hash, Id};
use std::collections::BTreeMap;

/// ディスクの上の印。これが同じなら、中身も同じとみなす
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stat {
    pub ino: u64,
    pub size: u64,
    pub mtime: i64,
    /// 人が戻せない時刻。取れない OS では、いつも 0
    pub ctime: i64,
}

/// 手元の控えの1件。この端末のフォルダに、いま置いてあるもの
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Row {
    /// フォルダにあるものの、名前と番号
    pub node: Node,
    /// ファイルなら、フォルダにある中身
    pub blob: Option<Blob>,
    pub spot: Spot,
    /// この端末で直した中身で、ほかのものに替わっていない。負けたときに、両方残すのはこの端末
    pub mine: bool,
    /// その1つ前の中身も、この端末で直した（[`crate::node::next_past`]）
    pub again: bool,
    /// サーバーが、この姿を受け取っている（手元で消えた件は、中身が同じなら、名前や場所が違っても true にする）
    pub confirmed: bool,
    /// 中身を最後に送った時刻
    pub sent_at: i64,
    /// 古い姿に戻されたのを、続けて直した回数と、その始まり
    pub fixes: (u8, i64),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Blob {
    /// 預けたファイルの ID。送る前で、まだ決まっていなければ空
    pub file: String,
    pub hash: Hash,
    pub size: u64,
}

/// ディスクの上の場所
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Spot {
    /// 入っているフォルダの件。いちばん上なら None。サーバーの親とは、違うことがある（[`crate::tree`]）
    pub parent: Option<Id>,
    /// ディスクでの名前。サーバーの名前とは、違うことがある（[`crate::name::on_disk`]）
    pub name: String,
    pub stat: Stat,
    /// これを見た時刻
    pub seen: i64,
}

pub type Rows = BTreeMap<Id, Row>;

/// サーバーの1件。同期の部品が持つ姿で、まだ送っていない自分の分も入っている
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum There {
    Live(Box<Live>),
    /// 消した印が届いている。中身は、どの版をいつ消したかの印（[`crate::consent::mark`]）。分からなければ None
    Gone(Option<String>),
    /// 「消してよい」の答え。フォルダにもファイルにもならない
    Consent(Box<Consent>, String),
    /// 形が読めない。触らない
    Strange,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Live {
    pub node: Node,
    pub blob: Option<Blob>,
    /// サーバーに中身がない
    pub missing: bool,
    /// この版の番号。サーバーの `ver` か、まだ送っていない自分の書き込みなら、その番号（届くと、そのまま `ver` になる）
    pub ver: String,
    /// まだ送っていない、自分の変更がある
    pub pending: bool,
}

/// 入っていない件は「まだ分からない」。消えたとはみなさない
pub type Server = BTreeMap<Id, There>;

impl There {
    /// `ver` は消した印の番号、`was` は消した版の番号
    pub fn gone(ver: &str, was: Option<&str>) -> There {
        There::Gone(was.map(|was| crate::consent::mark(ver, was)))
    }
    /// 件の `data` を読む
    pub fn live(data: &str, blob: Option<Blob>, missing: bool, ver: String, pending: bool) -> There {
        if let Some(consent) = crate::consent::read(data) {
            return There::Consent(Box::new(consent), ver);
        }
        match crate::node::read(data) {
            Some(node) if (node.kind == Kind::File) == blob.is_some() => There::Live(Box::new(Live { node, blob, missing, ver, pending })),
            _ => There::Strange,
        }
    }
    pub fn as_live(&self) -> Option<&Live> {
        match self {
            There::Live(live) => Some(live),
            _ => None,
        }
    }
}

fn turn<'a>(node: &'a Node, blob: &'a Option<Blob>) -> Option<Turn<'a>> {
    blob.as_ref().map(|b| Turn { hash: &b.hash, content: node.content, past: &node.past })
}
impl Row {
    pub fn turn(&self) -> Option<Turn<'_>> {
        turn(&self.node, &self.blob)
    }
}
impl Live {
    pub fn turn(&self) -> Option<Turn<'_>> {
        turn(&self.node, &self.blob)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sort {
    File,
    Dir,
    Link,
    /// パイプ、ソケットなど。開かない
    Other,
}

/// いまのフォルダにあるもの1つ
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    /// 入っているフォルダの、一覧での番号。いちばん上なら None
    pub up: Option<usize>,
    /// 文字として読めなければ None
    pub name: Option<String>,
    pub sort: Sort,
    pub stat: Stat,
    /// 実行できる印。OS にない印なら None
    pub exec: Option<bool>,
    /// 中身を読んであれば、そのハッシュ。いまの `stat` のときのもの
    pub hash: Option<Hash>,
    /// 書き終わって、静かになっている
    pub calm: bool,
    /// アプリが開いている（鍵のファイルがある）
    pub locked: bool,
    /// 中を読めないフォルダ
    pub unread: bool,
}

/// フォルダの一覧。入っているフォルダが、必ず先に来る
pub type Scan = Vec<Entry>;
