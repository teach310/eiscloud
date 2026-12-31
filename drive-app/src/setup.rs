//! 使い始める所と、設定の保存。
//!
//! 何度呼んでも続きから進む。本人のフォルダは、作るだけで、空にも、動かしもしない。

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use eiscloud_client::cloud::owner;
use eiscloud_client::protocol::Scope;
use eiscloud_client::store::Store as Records;
use eiscloud_client::{Cloud, Code, Options, Outcome};
use eisdrive::gate::{Answer, Limits, Question};
use eisdrive::name::Os;
use eisdrive::plan::Settings;
use eisdrive::ports::{Ask, Bin};
use eisdrive::state::{Blob, Server};
use eisdrive::tree::Place;
use eisdrive_disk::local::{LocalDisk, OWN};
use eisdrive_link::{Area, Fetched, Remote};
use eisdrive_store::Store;
use eisdrive_sync::{AdoptError, Engine};
use tokio::task::LocalSet;

use crate::Connector;

pub const SERVICE: &str = "drive";
/// 親のフォルダの中に作る2つ
pub const MINE: &str = "自分だけ";
pub const FAMILY: &str = "家族";

const FILE: &str = "config";
const NEW: &str = "config.new";
const HEAD: &str = "eisdrive-app 1";

/// 保存する設定。登録番号は入れない
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Config {
    pub url: String,
    /// そろえる親のフォルダ
    pub folder: PathBuf,
    /// 「自分だけ」のまとまり。使い始める途中なら None
    mine: Option<String>,
    family: Option<String>,
}

impl Config {
    /// 使い始めたあとの設定。まだなら None。知らない版と壊れたものは、エラー
    pub fn load(data: &Path) -> Result<Option<Config>, Error> {
        Ok(read(data)?.filter(|c| c.mine.is_some()))
    }
    pub(crate) fn groups(&self) -> Vec<(Area, String)> {
        let mine = self.mine.iter().map(|g| (Area::Mine, g.clone()));
        mine.chain(self.family.iter().map(|g| (Area::Family, g.clone()))).collect()
    }
    /// `person` の登録が、使い始めた人と違う。使い始める前と、登録がないときは false
    fn other_person(&self, person: Option<&str>) -> bool {
        person.is_some_and(|p| self.mine.as_deref().is_some_and(|mine| owner(mine) != p))
    }
    /// そろえるフォルダ。見張る側も使う
    pub fn folders(&self) -> Vec<(Area, PathBuf)> {
        self.groups().iter().map(|&(area, _)| (area, self.folder.join(name(area)))).collect()
    }
    fn text(&self) -> Option<String> {
        let folder = self.folder.to_str()?;
        let mut out = format!("{HEAD}\nurl {}\nfolder {folder}\n", self.url);
        for (key, value) in [("mine", &self.mine), ("family", &self.family)] {
            if let Some(value) = value {
                out.push_str(&format!("{key} {value}\n"));
            }
        }
        // 1行に1つ。改行が入ると、読み戻せない
        (out.lines().count() == 3 + usize::from(self.mine.is_some()) + usize::from(self.family.is_some())).then_some(out)
    }
    fn parse(text: &str) -> Result<Config, Error> {
        let mut lines = text.strip_suffix('\n').ok_or(Error::Broken)?.split('\n');
        match lines.next() {
            Some(HEAD) => {}
            Some(head) if head.starts_with("eisdrive-app ") => return Err(Error::Newer),
            _ => return Err(Error::Broken),
        }
        let (mut url, mut folder, mut mine, mut family) = (None, None, None, None);
        for line in lines {
            let (key, value) = line.split_once(' ').ok_or(Error::Broken)?;
            let slot = match key {
                "url" => &mut url,
                "folder" => &mut folder,
                "mine" => &mut mine,
                "family" => &mut family,
                _ => return Err(Error::Broken),
            };
            if value.is_empty() || slot.replace(value.to_owned()).is_some() {
                return Err(Error::Broken);
            }
        }
        let folder = PathBuf::from(folder.ok_or(Error::Broken)?);
        if !folder.is_absolute() || (family.is_some() && mine.is_none()) {
            return Err(Error::Broken);
        }
        Ok(Config { url: url.ok_or(Error::Broken)?, folder, mine, family })
    }
}

fn name(area: Area) -> &'static str {
    match area {
        Area::Mine => MINE,
        Area::Family => FAMILY,
    }
}

fn read(data: &Path) -> Result<Option<Config>, Error> {
    match fs::read_to_string(data.join(FILE)) {
        Ok(text) => Config::parse(&text).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(Error::Broken),
        Err(e) => Err(e.into()),
    }
}

/// 同じフォルダに書き切ってから、付け替える。本人だけが読める
fn write(data: &Path, config: &Config) -> Result<(), Error> {
    let text = config.text().ok_or(Error::Path)?;
    let new = data.join(NEW);
    // 前に落ちたときの書きかけ
    match fs::remove_file(&new) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    fs::rename(&new, data.join(FILE))?;
    File::open(data)?.sync_all()?;
    Ok(())
}

/// 使い始めるときの入力
pub struct Request<'a> {
    pub url: &'a str,
    /// 登録番号。保存せず、エラーにも出さない。登録が済んでいれば使わない
    pub code: &'a str,
    /// 端末の名前
    pub name: &'a str,
    pub folder: &'a Path,
    pub data: &'a Path,
    /// 「家族」のまとまりがなければ、作る
    pub create_family: bool,
}

/// 名前、中身、ID、登録番号は入れない
#[derive(Debug)]
pub enum Error {
    /// 道が使えない（絶対の道でない、UTF-8 でない、改行がある）
    Path,
    /// データのフォルダと、そろえるフォルダが、重なっている
    Overlap,
    /// リンクか、フォルダでないものがある
    NotFolder,
    /// ほかの端末が使っているフォルダ
    Taken,
    /// ほかのプロセスが、このデータのフォルダを使っている
    Busy,
    /// 別のサーバーで使い始めている
    OtherServer,
    /// 使い始めた人と違う人の番号。今回作った登録は外すので、正しい番号で呼び直せる
    OtherPerson,
    /// 別のフォルダで使い始めている
    AlreadySetUp,
    /// 設定が、もっと新しい版のもの
    Newer,
    /// 設定が壊れている
    Broken,
    /// 通信の部品が断った理由
    Cloud(Code),
    Io(io::ErrorKind),
    /// 手元の記録のエラー
    Records,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Path => f.write_str("使えない道"),
            Error::Overlap => f.write_str("データのフォルダと、そろえるフォルダが重なっている"),
            Error::NotFolder => f.write_str("リンクか、フォルダでないものがある"),
            Error::Taken => f.write_str("ほかの端末が使っているフォルダ"),
            Error::Busy => f.write_str("ほかのプロセスが使っている"),
            Error::OtherServer => f.write_str("別のサーバーで使い始めている"),
            Error::OtherPerson => f.write_str("別の人で登録されている"),
            Error::AlreadySetUp => f.write_str("別のフォルダで使い始めている"),
            Error::Newer => f.write_str("設定が、新しい版のもの"),
            Error::Broken => f.write_str("設定が壊れている"),
            Error::Cloud(code) => f.write_str(code.as_str()),
            Error::Io(kind) => write!(f, "{kind}"),
            Error::Records => f.write_str("手元の記録のエラー"),
        }
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Io(e.kind())
    }
}
impl From<eisdrive_store::Error> for Error {
    fn from(_: eisdrive_store::Error) -> Error {
        Error::Records
    }
}
impl From<eiscloud_client::Error> for Error {
    fn from(e: eiscloud_client::Error) -> Error {
        Error::Cloud(e.0)
    }
}

/// あるところまでリンクをたどった、本当の道
fn real(path: &Path) -> Result<PathBuf, Error> {
    match path.canonicalize() {
        Ok(path) => Ok(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let (Some(up), Some(last)) = (path.parent(), path.file_name()) else { return Err(Error::Path) };
            Ok(real(up)?.join(last))
        }
        Err(e) => Err(e.into()),
    }
}

/// `inner` が `outer` そのものか、その中にある。大文字小文字を区別しないディスクのために、番号でも見る
fn within(inner: &Path, outer: &Path) -> bool {
    let id = |p: &Path| fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    let outer_id = id(outer);
    inner.starts_with(outer) || outer_id.is_some() && inner.ancestors().any(|p| id(p) == outer_id)
}

/// あるなら、リンクでないフォルダ
fn folder_or_none(path: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => Ok(true),
        Ok(_) => Err(Error::NotFolder),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// 道を確認して、本当の道にする。何も作らない
fn check(request: &Request<'_>) -> Result<(PathBuf, PathBuf), Error> {
    for path in [request.folder, request.data] {
        if !path.is_absolute() || path.to_str().is_none_or(|p| p.contains('\n')) {
            return Err(Error::Path);
        }
        folder_or_none(path)?;
    }
    let (folder, data) = (real(request.folder)?, real(request.data)?);
    let places = [folder.join(MINE), folder.join(FAMILY)];
    for place in &places {
        folder_or_none(place)?;
        if within(&data, place) || within(place, &data) {
            return Err(Error::Overlap);
        }
    }
    if within(&places[0], &places[1]) || within(&places[1], &places[0]) {
        return Err(Error::Overlap);
    }
    // 記録がないのに印があれば、ほかの端末のもの
    if !data.join("state/drive.db").exists() && places.iter().any(|p| p.join(OWN).join("id").symlink_metadata().is_ok()) {
        return Err(Error::Taken);
    }
    Ok((folder, data))
}

/// 使い始める。通信を待つので、画面のスレッドでは呼ばない
pub fn setup(request: &Request<'_>, connect: &Connector) -> Result<Config, Error> {
    let (folder, data) = check(request)?;
    if request.url.is_empty() || request.url.contains(['\n', ' ']) {
        return Err(Error::Path);
    }
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&data)?;
    fs::set_permissions(&data, fs::Permissions::from_mode(0o700))?;
    // 回している間と、2つ同時には進めない
    let _lock = crate::lock(&data)?.ok_or(Error::Busy)?;
    let before = read(&data)?;
    let store = Store::open(&data.join("state"))?;
    let done = before.as_ref().filter(|c| c.mine.is_some());
    if done.is_some_and(|c| c.folder != folder) {
        return Err(Error::AlreadySetUp);
    }
    // 使い始めたあとは、ほかのサーバーに何も送らない
    if done.is_some_and(|c| c.url != request.url) {
        return Err(Error::OtherServer);
    }
    let (net, outside) = connect(request.url)?;
    let records = Rc::new(Records::open(&data.join("cloud"))?);

    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let config = LocalSet::new().block_on(&runtime, async {
        let options = Options { keep_files: false, ..Options::default() };
        let cloud = Cloud::open(records, net, outside, options).await?;
        // 登録した先と違うサーバーに、鍵を送らない
        if cloud.person().is_some() && before.as_ref().is_none_or(|c| c.url != request.url) {
            return Err(Error::OtherServer);
        }
        let mut config = Config { url: request.url.into(), folder: folder.clone(), mine: None, family: None };
        if let Some(done) = done {
            config = done.clone();
        } else {
            write(&data, &config)?;
        }
        let fresh = cloud.person().is_none();
        // 違う人の登録が残っていたら（外せなかった分）、何も通信しない
        if config.other_person(cloud.person().as_deref()) {
            return Err(Error::OtherPerson);
        }
        if fresh || cloud.sync().await == Outcome::Unregistered {
            cloud.register(request.code, request.name).await?;
        }
        // 登録がなければ、番号の人で登録される。使い始めた人かは、毎回確認する
        if done.is_some() {
            // 同期の前に見る。違う人の登録では、何も送らず、受け取らない
            if config.other_person(cloud.person().as_deref()) {
                if fresh {
                    withdraw(&cloud).await?;
                }
                return Err(Error::OtherPerson);
            }
            synced(&cloud).await?;
            let groups = cloud.groups(SERVICE)?;
            if !groups.iter().any(|g| g.mine && config.mine.as_ref() == Some(&g.group)) {
                return Err(Error::OtherPerson);
            }
        }
        // 決まったまとまりは替えない。手元の記録は前のまとまりの件なので、替えると、ないものを消されたと読む
        if config.mine.is_none() {
            config.mine = Some(group(&cloud, Scope::Private, true).await?.ok_or(Error::Cloud(Code::Server))?);
        }
        if config.family.is_none() {
            config.family = group(&cloud, Scope::Family, request.create_family).await?;
        }
        Ok::<_, Error>(config)
    })?;

    adopt(store, &config, done)?;
    write(&data, &config)?;
    Ok(config)
}

/// 通信の記録の登録が、使い始めた人と違うか。何も通信しない。同期を始める前に見る
pub(crate) fn registered_to_other(config: &Config, data: &Path, connect: &Connector) -> Result<bool, Error> {
    let (net, outside) = connect(&config.url)?;
    let records = Rc::new(Records::open(&data.join("cloud"))?);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    LocalSet::new().block_on(&runtime, async {
        let options = Options { keep_files: false, ..Options::default() };
        let cloud = Cloud::open(records, net, outside, options).await?;
        Ok(config.other_person(cloud.person().as_deref()))
    })
}

/// いま作ったばかりの登録を外して、次の番号を使えるようにする。同期していないので、手元の記録には、登録のほかに何もない。
/// 登録がなかった記録には、送れていない変更もない（書くには登録が要り、登録が消えるのは、記録を全部消すときだけ）
async fn withdraw(cloud: &Cloud) -> Result<(), Error> {
    // サーバーに端末を残さない。届かなくても、手元の登録は外す。残った端末の鍵は、ここで消える
    if let Ok(me) = cloud.me().await {
        let _ = cloud.remove_device(&me.device).await;
    }
    let _ = cloud.forget().await?;
    Ok(())
}

async fn synced(cloud: &Cloud) -> Result<(), Error> {
    match cloud.sync().await {
        Outcome::Ok => Ok(()),
        Outcome::Offline => Err(Error::Cloud(Code::Offline)),
        Outcome::Unregistered => Err(Error::Cloud(Code::Unregistered)),
        Outcome::Error => Err(Error::Cloud(Code::Server)),
    }
}

/// 見えているまとまりのうち、通し番号（いまの共有の状態になった順。切り替え直すと後ろに付く）が最小のもの。
/// 自分で作ったものを受け取ったあとなら、番号がより小さいものも必ず見えているので、同時に作った端末どうしでも、同じものになる。
/// ID の順にはしない。あとから届いたものの ID が小さいと、先に決めた端末と食い違う
fn find(cloud: &Cloud, scope: Scope) -> Result<Option<String>, Error> {
    let mut first: Option<(i64, String)> = None;
    for g in cloud.groups(SERVICE)? {
        if g.scope != scope || !(g.mine || scope == Scope::Family) {
            continue;
        }
        let Some(seq) = cloud.group_seq(&g.group)? else { continue };
        if first.as_ref().is_none_or(|(before, _)| seq < *before) {
            first = Some((seq, g.group));
        }
    }
    Ok(first.map(|(_, group)| group))
}

/// 同期が最後まで終わってから探し、なければ作って、サーバーが受け取ったことを確認する
async fn group(cloud: &Cloud, scope: Scope, create: bool) -> Result<Option<String>, Error> {
    synced(cloud).await?;
    if let Some(group) = find(cloud, scope)? {
        return Ok(Some(group));
    }
    if !create {
        return Ok(None);
    }
    cloud.write(|w| w.create_group(SERVICE, scope)).await.map_err(|e| Error::Cloud(e.code))?;
    synced(cloud).await?;
    if cloud.pending_count()? > 0 {
        return Err(Error::Cloud(Code::Server));
    }
    Ok(Some(find(cloud, scope)?.ok_or(Error::Cloud(Code::Server))?))
}

/// 使い始め済みのフォルダには、触らない（別のディスクが外れている、作り直された、などのため）
fn adopt(store: Store, config: &Config, done: Option<&Config>) -> Result<(), Error> {
    let random = Box::new(|| {
        let mut bytes = [0; 16];
        eiscloud_client::outside::entropy(&mut bytes);
        bytes
    });
    let mut engine = Engine::new(store, Unused, Unused, Unused, random);
    let new: Vec<_> = config.folders().into_iter().filter(|f| done.is_none_or(|d| !d.folders().contains(f))).collect();
    for (area, folder) in new {
        if !folder_or_none(&folder)? {
            fs::create_dir_all(&folder)?;
        }
        let place = Place { os: Os::Linux, root: folder.as_os_str().len(), path: 1024 };
        let settings = Settings { place, limits: Limits::default(), offset: 0, most: None, large: 0, large_wait: 0 };
        engine.add(area, LocalDisk::open(&folder)?, settings);
        engine.adopt(area).map_err(|e| match e {
            AdoptError::Taken => Error::Taken,
            AdoptError::Io(e) => e.into(),
            AdoptError::Unknown | AdoptError::Records(_) => Error::Records,
        })?;
    }
    Ok(())
}

/// [`Engine::adopt`] は、サーバーもゴミ箱も画面も使わない
struct Unused;
fn unused<T>() -> io::Result<T> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}
impl Bin for Unused {
    fn put(&self, _: &Path) -> io::Result<PathBuf> {
        unused()
    }
}
impl Ask for Unused {
    fn show(&self, _: &[&Question]) {}
    fn answers(&self) -> Vec<(u64, Answer)> {
        Vec::new()
    }
}
impl Remote for Unused {
    fn state(&mut self, _: Area) -> io::Result<Option<Server>> {
        unused()
    }
    fn version(&mut self, _: Area, _: &str) -> io::Result<Option<String>> {
        unused()
    }
    fn spool(&mut self, _: Area) -> io::Result<PathBuf> {
        unused()
    }
    fn upload(&mut self, _: Area, _: &Path, _: eisdrive::Hash, _: u64) -> io::Result<String> {
        unused()
    }
    fn put(&mut self, _: Area, _: &str, _: &str, _: Option<&Blob>, _: Option<&str>) -> io::Result<bool> {
        unused()
    }
    fn delete(&mut self, _: Area, _: &str, _: &str, _: &str) -> io::Result<bool> {
        unused()
    }
    fn fetch(&mut self, _: Area, _: &str, _: &Blob) -> io::Result<Fetched> {
        unused()
    }
    fn release(&mut self, _: Area, _: &Path) -> io::Result<()> {
        unused()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// このプロセスだけの、一時フォルダ
    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Temp {
            let dir = std::env::temp_dir().join(format!("eisdrive-app-{name}-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Temp(dir.canonicalize().unwrap())
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn config() -> Config {
        Config { url: "http://127.0.0.1:1".into(), folder: "/x/a b".into(), mine: Some("m".into()), family: Some("f".into()) }
    }

    #[test]
    fn 書いたとおりに読み戻し_本人だけが読める() {
        let dir = Temp::new("config");
        assert_eq!(Config::load(&dir.0).unwrap(), None);
        write(&dir.0, &config()).unwrap();
        assert_eq!(Config::load(&dir.0).unwrap(), Some(config()));
        assert_eq!(fs::metadata(dir.0.join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        // 使い始める途中のものは、まだ使わない
        write(&dir.0, &Config { mine: None, family: None, ..config() }).unwrap();
        assert_eq!(Config::load(&dir.0).unwrap(), None);
    }

    #[test]
    fn 知らない版と壊れたものは_断って_上書きしない() {
        let dir = Temp::new("broken");
        let good = config().text().unwrap();
        let data = dir.0.join("data");
        fs::create_dir(&data).unwrap();
        for bad in ["", "x\n", "eisdrive-app 2\n", &good[..good.len() - 1], &format!("{good}url y\n"), &format!("{good}z 1\n")] {
            fs::write(data.join(FILE), bad).unwrap();
            assert!(matches!(Config::load(&data), Err(Error::Broken | Error::Newer)), "{bad:?}");
            let request = Request {
                url: "http://127.0.0.1:1",
                code: "c",
                name: "n",
                folder: &dir.0.join("folder"),
                data: &data,
                create_family: false,
            };
            assert!(matches!(setup(&request, &crate::connector()), Err(Error::Broken | Error::Newer)));
            assert_eq!(fs::read_to_string(data.join(FILE)).unwrap(), bad);
        }
    }

    #[test]
    fn 重なる道と_リンクと_ほかの端末の印は断る() {
        let dir = Temp::new("check");
        let at = |p: &str| dir.0.join(p);
        let tried = |folder: PathBuf, data: PathBuf| {
            check(&Request { url: "u", code: "c", name: "n", folder: &folder, data: &data, create_family: false })
        };
        assert!(tried(at("f"), at("d")).is_ok());
        assert!(matches!(tried(at("f"), at("f/自分だけ/d")), Err(Error::Overlap)));
        assert!(matches!(tried(at("f"), at("f/家族")), Err(Error::Overlap)));
        assert!(matches!(tried(at("f"), at("f")), Err(Error::Overlap)));
        assert!(matches!(tried(at("d/f"), at("d")), Err(Error::Overlap)));
        assert!(matches!(tried("f".into(), at("d")), Err(Error::Path)));
        fs::create_dir_all(at("linked/real")).unwrap();
        std::os::unix::fs::symlink(at("linked/real"), at("linked/自分だけ")).unwrap();
        assert!(matches!(tried(at("linked"), at("d")), Err(Error::NotFolder)));
        std::os::unix::fs::symlink(at("linked/real"), at("link")).unwrap();
        assert!(matches!(tried(at("link"), at("d")), Err(Error::NotFolder)));
        // リンクの先がそろえるフォルダの中
        fs::create_dir_all(at("f/自分だけ/inner")).unwrap();
        std::os::unix::fs::symlink(at("f/自分だけ"), at("way")).unwrap();
        assert!(matches!(tried(at("f"), at("way/inner")), Err(Error::Overlap)));
        fs::create_dir_all(at("taken/家族/.eisdrive")).unwrap();
        fs::write(at("taken/家族/.eisdrive/id"), "1 1\n").unwrap();
        assert!(matches!(tried(at("taken"), at("d")), Err(Error::Taken)));
        assert!(!at("d").exists(), "確認では何も作らない");
    }
}
