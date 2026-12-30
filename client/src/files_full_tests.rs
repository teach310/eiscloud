//! 「置き場がいっぱい」の印（error = 'full'）は、送る対象から外れたら残らない

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use super::*;
use crate::outside::{Later, Net, Offline, Outside, PartInfo, Received, Reply, Wanted, entropy};
use crate::protocol::Scope;
use crate::store::Store;
use crate::{Body, Cloud, Options};

/// サーバーの代わり。登録と、試験が決めた返事だけをする
#[derive(Default)]
struct Script {
    /// /v1/files/begin の返事
    begin: Cell<u16>,
    /// 送っている間に、送信待ちを消す記録
    cancel: RefCell<Option<PathBuf>>,
}
impl Outside for Script {
    fn now(&self) -> i64 {
        1_900_000_000_000
    }
    fn random(&self, out: &mut [u8]) {
        entropy(out);
    }
    fn sleep(&self, _: u64) -> Later<'_, ()> {
        Box::pin(std::future::pending())
    }
    fn offload(&self, work: Box<dyn FnOnce() + Send>) -> Later<'_, ()> {
        work();
        Box::pin(async {})
    }
}
impl Net for Script {
    fn call<'a>(&'a self, path: &'a str, _: Option<&'a str>, _: String) -> Later<'a, std::result::Result<Reply, Offline>> {
        let ok = |body: String| Ok(Reply { status: 200, body, server: None });
        let [p, d, k, s, v] = ["a", "b", "c", "d", "e"].map(|c| c.repeat(32));
        let reply = match path {
            "/v1/register" => ok(format!(r#"{{"person":"{p}","device":"{d}","key":"{k}","secret":"{s}","server":"{v}"}}"#)),
            "/v1/files/begin" => {
                if let Some(dir) = self.cancel.borrow().as_ref() {
                    Store::open(dir).expect("開く").raw.execute("DELETE FROM outbox", []).expect("取り消す");
                }
                Ok(Reply { status: self.begin.get(), body: "{}".into(), server: None })
            }
            _ => Err(Offline),
        };
        Box::pin(async move { reply })
    }
    fn send<'a>(&'a self, _: &'a str, _: PartInfo<'a>, _: Body, _: &'a dyn Fn(u64)) -> Later<'a, std::result::Result<Reply, Offline>> {
        Box::pin(async { Err(Offline) })
    }
    fn receive<'a>(&'a self, _: &'a str, _: Wanted<'a>, _: u64) -> Later<'a, std::result::Result<Received, Offline>> {
        Box::pin(async { Err(Offline) })
    }
}

struct Site {
    dir: PathBuf,
    script: Rc<Script>,
    cloud: Cloud,
    group: String,
    file: String,
}
impl Drop for Site {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
impl Site {
    /// ファイルを1つ足して件に付け、置き場がいっぱいで断られたところ
    async fn full() -> Site {
        let mut name = [0; 8];
        entropy(&mut name);
        let dir = std::env::temp_dir().join(format!("eiscloud-full-{:016x}", u64::from_le_bytes(name)));
        let script = Rc::new(Script::default());
        let store = Rc::new(Store::open(&dir).expect("開く"));
        let cloud = Cloud::open(store, script.clone(), script.clone(), Options::default()).await.expect("開く");
        cloud.register("code", "device").await.expect("登録");
        let group = cloud.write(|w| w.create_group("g", Scope::Private)).await.expect("まとまり");
        let file = cloud.add_file(&group, &b"abc"[..]).await.expect("足す");
        let site = Site { dir, script, cloud, group, file };
        site.put(&[&site.file]).await;
        site.script.begin.set(507);
        site.cloud.send_queued().await;
        assert!(site.cloud.any_full().expect("読む"));
        site
    }
    async fn put(&self, files: &[&String]) {
        let files: Vec<String> = files.iter().map(|f| String::clone(f)).collect();
        self.cloud.write(|w| drop(w.put(&self.group, "item", "{}", &files))).await.expect("書く");
    }
    fn set(&self, sql: &str) {
        self.cloud.store.tx(|tx| tx.run(sql, [])).expect("書く");
    }
    fn tx(&self, work: impl FnOnce(&Tx<'_>) -> Result<()>) {
        self.cloud.store.tx(work).expect("書く");
    }
    fn any_full(&self) -> bool {
        self.cloud.any_full().expect("読む")
    }
    fn error(&self) -> Option<String> {
        let sql = "SELECT error FROM files WHERE id = ?";
        self.cloud.store.read(|tx| tx.get(sql, [&self.file], |r| r.get(0))).expect("読む").expect("行")
    }
    fn key(&self) -> String {
        self.cloud.me_now().expect("登録").key
    }
    fn stored(&self) -> Stored {
        let sql = format!("SELECT {STORED} FROM files WHERE id = ?");
        self.cloud.store.read(|tx| tx.get(&sql, [&self.file], stored)).expect("読む").expect("行")
    }
    fn file_ref(&self) -> FileRef {
        let f = self.stored();
        let hash = "0".repeat(64);
        self.set(&format!("UPDATE files SET hash = '{hash}'"));
        FileRef { id: f.id, size: f.size as i64, hash, missing: true }
    }
}

fn run(test: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread().build().expect("runtime").block_on(test);
}

/// 送り直している途中のファイルが、要らないと言われる。added が 0 なら、受け取ったもの
async fn unwanted(added: i64) -> Site {
    let site = Site::full().await;
    site.set(&format!("UPDATE files SET resend = 1, ask = 1, added = {added}"));
    site.set("DELETE FROM outbox");
    assert!(site.any_full(), "送り直すものは、書き込みがなくても数える");
    site.cloud.unwanted(&site.key(), &site.stored()).expect("要らない");
    assert!(!site.any_full());
    site
}

#[test]
fn 要らないと言われたものが_missingで戻っても_いっぱいにしない() {
    run(async {
        let site = unwanted(1).await;
        let f = site.file_ref();
        site.tx(|tx| missing(tx, &site.group, &f));
        assert!(site.stored().resend);
        assert!(!site.any_full());
    });
}

#[test]
fn 要らないと言われたものが_巻き戻りで戻っても_いっぱいにしない() {
    run(async {
        let site = unwanted(0).await;
        let person = site.cloud.me_now().expect("登録").person;
        site.tx(|tx| rewound(tx, &person, "from"));
        assert!(site.stored().resend);
        assert!(!site.any_full());
    });
}

#[test]
fn まとまりが見えないと断られたものは_見直して戻っても_いっぱいにしない() {
    run(async {
        let site = Site::full().await;
        site.cloud.refused(&site.key(), &site.stored()).await.expect("断る");
        assert!(!site.any_full());
        // サーバーから、このまとまりがまた届いた
        let person = site.cloud.me_now().expect("登録").person;
        site.set(&format!("INSERT INTO groups VALUES ('{}', 'g', '{person}', 'private', 0, 0, 0, 1, 0)", site.group));
        site.tx(|tx| check(tx, 0, &Cell::new(false)));
        let denied = site.cloud.store.read(|tx| tx.get("SELECT denied FROM files", [], |r| r.get::<_, bool>(0))).expect("読む");
        assert_eq!(denied, Some(false));
        assert!(!site.any_full());
    });
}

#[test]
fn 断られている行は数えず_送り直す行は数える() {
    run(async {
        let site = Site::full().await;
        site.set("UPDATE files SET denied = 1");
        assert!(!site.any_full());
        site.set("UPDATE files SET denied = 0, resend = 1");
        site.set("DELETE FROM outbox");
        assert!(site.any_full());
    });
}

#[test]
fn まとめて書いて外したファイルは_付け直しても_いっぱいにしない() {
    run(async {
        let site = Site::full().await;
        site.put(&[&site.file]).await;
        assert!(site.any_full(), "付けたままなら、印は残す");
        site.put(&[]).await;
        assert_eq!(site.error(), None);
        site.put(&[&site.file]).await;
        assert!(!site.any_full());
    });
}

#[test]
fn 取りやめた書き込みの_ほかのファイルは_いっぱいにしない() {
    run(async {
        let site = Site::full().await;
        let other = site.cloud.add_file(&site.group, &b"xy"[..]).await.expect("足す");
        site.put(&[&site.file, &other]).await;
        assert!(site.any_full());
        assert!(site.cloud.stop_file(&site.group, &other).await.expect("取りやめる"));
        assert_eq!(site.error(), None);
    });
}

#[test]
fn 送っている間に書き込みが消えたら_印を付けない() {
    run(async {
        let site = Site::full().await;
        site.set("UPDATE files SET error = NULL");
        *site.script.cancel.borrow_mut() = Some(site.dir.clone());
        site.cloud.send_queued().await;
        assert_eq!(site.error(), None);
    });
}

#[test]
fn 中身が違うと分かった印は_消さない() {
    run(async {
        let site = Site::full().await;
        site.set("UPDATE files SET error = 'changed', resend = 1");
        site.cloud.unwanted(&site.key(), &site.stored()).expect("要らない");
        assert_eq!(site.error().as_deref(), Some("changed"));
    });
}
