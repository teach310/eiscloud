//! サーバーとやりとりする JSON を、作る、読む

use std::fmt::Write;

use crate::error::{Code, Result};
use crate::json::{Object, Raw, push_string};
use crate::protocol::{DATA_DEPTH, Scope, Status};

// ---- 作る ----

/// オブジェクトを、頭から順に書く
pub(crate) struct Json(String);
impl Json {
    pub fn new() -> Json {
        Json("{".into())
    }
    fn key(&mut self, key: &str) {
        if self.0.len() > 1 {
            self.0.push(',');
        }
        let _ = write!(self.0, "\"{key}\":");
    }
    /// もう JSON になっている値
    pub fn raw(mut self, key: &str, json: &str) -> Json {
        self.key(key);
        self.0.push_str(json);
        self
    }
    pub fn text(mut self, key: &str, v: &str) -> Json {
        self.key(key);
        push_string(&mut self.0, v);
        self
    }
    /// なければ null
    pub fn maybe(self, key: &str, v: Option<&str>) -> Json {
        match v {
            Some(v) => self.text(key, v),
            None => self.raw(key, "null"),
        }
    }
    /// なければ、項目ごと書かない
    pub fn some(self, key: &str, v: Option<&str>) -> Json {
        match v {
            Some(v) => self.text(key, v),
            None => self,
        }
    }
    pub fn int(mut self, key: &str, v: i64) -> Json {
        self.key(key);
        let _ = write!(self.0, "{v}");
        self
    }
    pub fn flag(self, key: &str, v: bool) -> Json {
        self.raw(key, if v { "true" } else { "false" })
    }
    pub fn texts<S: AsRef<str>>(mut self, key: &str, list: &[S]) -> Json {
        self.key(key);
        push_texts(&mut self.0, list);
        self
    }
    pub fn files(mut self, key: &str, list: &[FileRef]) -> Json {
        if list.is_empty() {
            return self;
        }
        self.key(key);
        self.0.push('[');
        for (n, f) in list.iter().enumerate() {
            if n > 0 {
                self.0.push(',');
            }
            self.0.push_str(&Json::new().text("id", &f.id).int("size", f.size).text("hash", &f.hash).flag("missing", f.missing).end());
        }
        self.0.push(']');
        self
    }
    pub fn end(mut self) -> String {
        self.0.push('}');
        self.0
    }
}
pub(crate) fn push_texts<S: AsRef<str>>(out: &mut String, list: &[S]) {
    out.push('[');
    for (n, v) in list.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        push_string(out, v.as_ref());
    }
    out.push(']');
}

// ---- 読む ----

/// 形が違う返事は、サーバーのおかしな返事として扱う
pub(crate) struct Fields<'a>(Object<'a>);
impl<'a> Fields<'a> {
    pub fn parse(text: &'a str) -> Result<Fields<'a>> {
        Fields::of(Raw::parse(text))
    }
    pub fn of(v: Option<Raw<'a>>) -> Result<Fields<'a>> {
        Ok(Fields(v.and_then(Raw::object).ok_or(Code::Server)?))
    }
    pub fn get(&self, key: &str) -> Option<Raw<'a>> {
        self.0.get(key).filter(|v| !v.is_null())
    }
    pub fn maybe(&self, key: &str) -> Option<String> {
        Some(self.get(key)?.string()?.into_owned())
    }
    pub fn text(&self, key: &str) -> Result<String> {
        Ok(self.maybe(key).ok_or(Code::Server)?)
    }
    pub fn maybe_int(&self, key: &str) -> Option<i64> {
        // 番号も時刻も 2^53 より小さいので、ちょうど表せる
        Some(self.get(key)?.number()? as i64)
    }
    pub fn int(&self, key: &str) -> Result<i64> {
        Ok(self.maybe_int(key).ok_or(Code::Server)?)
    }
    pub fn flag(&self, key: &str) -> bool {
        self.get(key).is_some_and(Raw::truthy)
    }
    pub fn scope(&self, key: &str) -> Result<Scope> {
        Ok(Scope::parse(&self.text(key)?).ok_or(Code::Server)?)
    }
    /// なければ、おかしな返事。空とみなすと、結果がまだ届いていないものとして、送り続けてしまう
    pub fn list(&self, key: &str) -> Result<Vec<Raw<'a>>> {
        Ok(self.maybe_list(key)?.ok_or(Code::Server)?)
    }
    pub fn maybe_list(&self, key: &str) -> Result<Option<Vec<Raw<'a>>>> {
        self.get(key).map(|v| v.array(usize::MAX).ok_or_else(|| Code::Server.into())).transpose()
    }
    pub fn data(&self, key: &str) -> Result<String> {
        self.0.get(key).map_or(Ok("null".into()), |v| Ok(v.rewrite(DATA_DEPTH).ok_or(Code::Server)?))
    }
    pub fn files(&self) -> Result<Vec<FileRef>> {
        let one = |v| {
            let f = Fields::of(Some(v))?;
            Ok(FileRef { id: f.text("id")?, size: f.int("size")?, hash: f.text("hash")?, missing: f.flag("missing") })
        };
        self.maybe_list("files")?.unwrap_or_default().into_iter().map(one).collect()
    }
}
pub(crate) fn status(v: Raw<'_>) -> Result<Status> {
    Ok(v.string().and_then(|s| Status::parse(&s)).ok_or(Code::Server)?)
}

/// 版が使うファイル1つ。hash は、部分ごとの SHA-256（16進）をつなげた文字の SHA-256
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRef {
    pub id: String,
    pub size: i64,
    pub hash: String,
    /// 中身がサーバーにない
    pub missing: bool,
}

/// この端末の登録
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Account {
    pub key: String,
    pub device: String,
    pub person: String,
    /// 作り直したサーバーに、本人だと示すのに使う
    pub secret: String,
    /// 登録したサーバーの目印
    pub server: String,
    /// 前に登録していたサーバー
    pub past: Vec<String>,
}
impl Account {
    /// サーバーの返事か、手元に残した形
    pub fn parse(text: &str) -> Option<Account> {
        let f = Fields::parse(text).ok()?;
        let past =
            f.maybe_list("past").ok()?.unwrap_or_default().into_iter().map(|v| Some(v.string()?.into_owned())).collect::<Option<_>>()?;
        let [key, device, person, secret, server] = ["key", "device", "person", "secret", "server"].map(|k| f.maybe(k));
        Some(Account { key: key?, device: device?, person: person?, secret: secret?, server: server?, past })
    }
    pub fn json(&self) -> String {
        Json::new()
            .text("key", &self.key)
            .text("device", &self.device)
            .text("person", &self.person)
            .text("secret", &self.secret)
            .text("server", &self.server)
            .texts("past", &self.past)
            .end()
    }
}

pub(crate) struct GroupRow {
    pub group: String,
    pub service: String,
    pub owner: String,
    pub scope: Scope,
    pub stamp: i64,
    pub seq: i64,
}
impl GroupRow {
    pub fn read(f: &Fields<'_>) -> Result<GroupRow> {
        Ok(GroupRow {
            group: f.text("group")?,
            service: f.text("service")?,
            owner: f.text("owner")?,
            scope: f.scope("scope")?,
            stamp: f.int("stamp")?,
            seq: f.int("seq")?,
        })
    }
}
pub(crate) struct ItemRow {
    pub group: String,
    pub id: String,
    pub deleted: bool,
    pub data: String,
    pub ver: String,
    pub stamp: i64,
    pub rev: i64,
    pub born: i64,
    pub seq: i64,
    pub was: Option<String>,
    pub known: Option<String>,
    pub files: Vec<FileRef>,
}
impl ItemRow {
    pub fn read(f: &Fields<'_>) -> Result<ItemRow> {
        Ok(ItemRow {
            group: f.text("group")?,
            id: f.text("id")?,
            deleted: f.flag("deleted"),
            data: f.data("data")?,
            ver: f.text("ver")?,
            stamp: f.int("stamp")?,
            rev: f.int("rev")?,
            born: f.int("born")?,
            seq: f.int("seq")?,
            was: f.maybe("was"),
            known: f.maybe("known"),
            files: f.files()?,
        })
    }
}

// ---- 使う側に渡すもの ----

/// 前の版
#[derive(Clone)]
pub struct Version {
    pub group: String,
    pub id: String,
    pub ver: String,
    /// JSON
    pub data: String,
    pub stamp: i64,
    pub rev: i64,
    /// 書いた人
    pub person: String,
    /// 同時に直して負けた版
    pub lost: bool,
    /// まとまりは「家族」だが、この版は「自分だけ」の間のもので、家族には見えていない
    pub owner_only: bool,
    pub files: Vec<FileRef>,
}
impl Version {
    fn read(f: &Fields<'_>) -> Result<Version> {
        Ok(Version {
            group: f.text("group")?,
            id: f.text("id")?,
            ver: f.text("ver")?,
            data: f.data("data")?,
            stamp: f.int("stamp")?,
            rev: f.int("rev")?,
            person: f.text("person")?,
            lost: f.flag("lost"),
            owner_only: f.flag("ownerOnly"),
            files: f.files()?,
        })
    }
}
pub struct History {
    pub versions: Vec<Version>,
    /// 続きを尋ねるときに渡す
    pub next: Option<i64>,
}
impl History {
    pub(crate) fn parse(text: &str) -> Result<History> {
        let f = Fields::parse(text)?;
        let versions = f.list("versions")?.into_iter().map(|v| Version::read(&Fields::of(Some(v))?)).collect::<Result<_>>()?;
        Ok(History { versions, next: f.maybe_int("next") })
    }
}
pub struct Trashed {
    pub version: Version,
    pub service: String,
    pub deleted_at: i64,
}
pub struct Trash {
    pub items: Vec<Trashed>,
    pub next: Option<i64>,
}
impl Trash {
    pub(crate) fn parse(text: &str) -> Result<Trash> {
        let f = Fields::parse(text)?;
        let one = |v| {
            let f = Fields::of(Some(v))?;
            Ok(Trashed { version: Version::read(&f)?, service: f.text("service")?, deleted_at: f.int("deletedAt")? })
        };
        Ok(Trash { items: f.list("items")?.into_iter().map(one).collect::<Result<_>>()?, next: f.maybe_int("next") })
    }
}
/// ファイルを置く場所の、使っている量と上限（バイト）
pub struct Usage {
    pub used: i64,
    pub limit: i64,
}
impl Usage {
    pub(crate) fn parse(text: &str) -> Result<Usage> {
        let f = Fields::parse(text)?;
        Ok(Usage { used: f.int("used")?, limit: f.int("limit")? })
    }
}
#[derive(Clone)]
pub struct Person {
    pub id: String,
    pub name: String,
}
impl Person {
    pub(crate) fn read(f: &Fields<'_>) -> Result<Person> {
        Ok(Person { id: f.text("id")?, name: f.text("name")? })
    }
}
pub struct Me {
    pub person: String,
    pub device: String,
    pub admin: bool,
    pub people: Vec<Person>,
}
impl Me {
    pub(crate) fn parse(text: &str) -> Result<Me> {
        let f = Fields::parse(text)?;
        let people = f.list("people")?.into_iter().map(|v| Person::read(&Fields::of(Some(v))?)).collect::<Result<_>>()?;
        Ok(Me { person: f.text("person")?, device: f.text("device")?, admin: f.flag("admin"), people })
    }
}
pub struct Device {
    pub id: String,
    pub person: String,
    pub name: String,
    pub created_at: i64,
}
impl Device {
    pub(crate) fn list(text: &str) -> Result<Vec<Device>> {
        let one = |v| {
            let f = Fields::of(Some(v))?;
            Ok(Device { id: f.text("id")?, person: f.text("person")?, name: f.text("name")?, created_at: f.int("createdAt")? })
        };
        Fields::parse(text)?.list("devices")?.into_iter().map(one).collect()
    }
}
