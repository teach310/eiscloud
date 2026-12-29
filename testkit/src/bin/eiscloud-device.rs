//! 本物の通信で動く端末。標準入力の1行を1つの頼みごととして順にして、1行ずつ答える。
//! test/device.test.ts と test/big-client.ts が、本物のサーバーにつなぎ、強制終了し、メモリを測る。
//!
//!     eiscloud-device <フォルダ> <サーバー>
//!
//! 環境変数 EISCLOUD_KEEP が no なら、サーバーから取り直せるファイルを、端末に残さない。
//! フォルダが - なら、記録を開かずに待つだけ。メモリを比べる元にする

#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::fs::File;
use std::io::BufRead as _;
use std::path::Path;
use std::rc::Rc;

use eiscloud_client::http::{Http, System};
use eiscloud_client::protocol::Scope;
use eiscloud_client::store::Store;
use eiscloud_client::{Cloud, Error, FileState, Options, Outcome};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, LocalSet, spawn_blocking, spawn_local};

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(dir), Some(url)) = (args.next(), args.next()) else { panic!("フォルダと、サーバー") };
    // 3つ目は、試験のための認証局の証明書
    let net = match args.next() {
        Some(ca) => Http::with_ca(&url, std::fs::read(ca).expect("証明書")),
        None => Http::new(&url),
    };
    let net = match net {
        Ok(net) => net,
        Err(e) => return println!("{e:?}"),
    };
    let (tell, mut lines) = mpsc::unbounded_channel();
    std::thread::spawn(move || std::io::stdin().lock().lines().map_while(Result::ok).try_for_each(|line| tell.send(line)));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(4).build().expect("始める");
    LocalSet::new().block_on(&runtime, async {
        if dir == "-" {
            println!("ready");
            return while lines.recv().await.is_some() {};
        }
        let store = Rc::new(Store::open(Path::new(&dir)).expect("開く"));
        let cloud = Rc::new(
            Cloud::open(
                store,
                Rc::new(net),
                Rc::new(System),
                Options { keep_files: std::env::var("EISCLOUD_KEEP").as_deref() != Ok("no"), ..Options::default() },
            )
            .await
            .expect("開く"),
        );
        println!("ready");
        let mut running = None;
        while let Some(line) = lines.recv().await {
            let answer = answer(&cloud, &line, &mut running).await;
            println!("{}", answer.unwrap_or_else(|e| format!("error {e}")));
        }
    });
}

fn outcome(o: Outcome) -> String {
    format!("{o:?}").to_lowercase()
}
async fn answer(cloud: &Rc<Cloud>, line: &str, running: &mut Option<JoinHandle<()>>) -> Result<String, Error> {
    let words: Vec<&str> = line.split(' ').collect();
    Ok(match words[..] {
        ["register", code] => cloud.register(code, "device").await.map(|()| "ok".into())?,
        ["group"] => cloud.write(|w| w.create_group("things", Scope::Private)).await?,
        // 大きさが bytes の件を count 件、200 件ずつ書く
        ["many", group, count, bytes] => {
            let (count, data) = (number(count), format!("\"{}\"", "x".repeat(number(bytes))));
            for from in (0..count).step_by(200) {
                cloud.write(|w| (from..count.min(from + 200)).for_each(|n| drop(w.put(group, &format!("i{n}"), &data, &[])))).await?;
            }
            "ok".into()
        }
        ["attach", group, item, path] => {
            let id = cloud.add_file(group, File::open(path).expect("開く")).await?;
            cloud.write(|w| w.put(group, item, "\"file\"", std::slice::from_ref(&id))).await?;
            id
        }
        // 置いてあるファイルを、写しを作らずに渡す
        ["staging"] => cloud.staging().await?.to_str().expect("文字").to_owned(),
        ["place", group, item, path] => {
            let added = cloud.add_placed(group, Path::new(path)).await?;
            cloud.write(|w| w.put(group, item, "\"file\"", std::slice::from_ref(&added.id))).await?;
            format!("{} {}", added.id, added.hash)
        }
        // 指定した場所に受け取る
        ["save", group, id, to] => cloud.save_file(group, id, None, Path::new(to), None).await?.hash,
        ["sync"] => outcome(cloud.sync().await),
        ["send"] => outcome(cloud.send_files().await),
        ["pending"] => cloud.pending_count()?.to_string(),
        ["items", group] => {
            let (mut count, mut bytes) = (0, 0);
            cloud.each_item(group, |i| (count, bytes) = (count + 1, bytes + i.data.len()))?;
            format!("{count} {bytes}")
        }
        ["groups"] => cloud.groups("things")?.into_iter().map(|g| g.group).collect::<Vec<_>>().join(" "),
        ["files"] => cloud.files(None)?.iter().fold(String::new(), |mut out, f| {
            let _ = write!(out, "{}:{}/{} ", if f.state == FileState::Here { "here" } else { "waiting" }, f.done, f.size);
            out
        }),
        // いくつかのファイルを同時に受け取って、to の中に、ID の名前で写す
        ["open", group, to, ref ids @ ..] => {
            let opening: Vec<_> = ids
                .iter()
                .map(|id| {
                    let (cloud, group, id, to) = (cloud.clone(), group.to_owned(), id.to_string(), Path::new(to).join(id));
                    spawn_local(async move {
                        let mut body = cloud.open_file(&group, &id, None, None).await?;
                        let copy = move || std::io::copy(&mut body, &mut File::create(to)?);
                        Ok::<_, Error>(spawn_blocking(copy).await.expect("写す")?)
                    })
                })
                .collect();
            let mut sum = 0;
            for one in opening {
                sum += one.await.expect("受け取る")?;
            }
            sum.to_string()
        }
        ["run", every] => {
            let (cloud, every) = (cloud.clone(), number(every) as u64);
            *running = Some(spawn_local(async move { match cloud.run(every).await {} }));
            "ok".into()
        }
        ["stop"] => {
            if let Some(running) = running.take() {
                running.abort();
            }
            "ok".into()
        }
        _ => panic!("知らない頼みごと"),
    })
}
fn number(s: &str) -> usize {
    s.parse().expect("数")
}
