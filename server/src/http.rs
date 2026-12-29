//! HTTP の窓口。ファイルの本文は、届いた分ずつディスクへ渡し、メモリに丸ごと載せない

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::fs::File;
use std::future::pending;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::header::{AUTHORIZATION, CONNECTION, CONTENT_LENGTH, HOST, HeaderMap, HeaderName, HeaderValue, IF_RANGE, RANGE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Version};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::{TcpListener, TcpSocket, TcpStream, lookup_host};
use tokio::runtime::Handle;
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::task::{spawn_blocking, yield_now};
use tokio::time::{interval, sleep, timeout};

use crate::accounts::{self, Caller};
use crate::app::{App, FILE_FINISH, FILE_GET, FILE_PART, Next, REGISTER, ROUTES, Reply, caller, file_key, tidy};
use crate::db::{Db, Error, Real};
use crate::disk::{Disk, Stopped, alone, alone_now, read_at};
use crate::files::{Files, Key, Plan};
use crate::log;
use crate::net::{Budget, Claim, Patient, counted};
use crate::protocol::{BODY_BYTES, PART_BYTES, is_hash};
use crate::seats::{Seat, Seats};
use crate::worker::{Failed, Lane, Worker};

const SWEEP: Duration = Duration::from_secs(60 * 60);
/// 席にいる端末が、外されていないかを見る間隔
const PRESENT: Duration = Duration::from_secs(1);
const REGISTER_BYTES: usize = 4096;
/// 見出しが届くのを待つ長さ
const HEADERS: Duration = Duration::from_secs(10);
/// 本文が、少しも届かない時間の上限。少しでも届けば、数え直す
const SILENT: Duration = Duration::from_secs(30);
/// 登録のない相手の本文は小さいので、全体の長さで切る
const REGISTERING: Duration = Duration::from_secs(60);
/// 止めるときに、途中の返事を待つ長さ
const CLOSING: Duration = Duration::from_secs(5);
/// 見出し全部の大きさの上限。1つの接続が使うメモリの上限にもなる
const HEADER_BYTES: usize = 16 * 1024;
/// OS が持つ、送る前の分の大きさ。大きいと、遅い相手が読んでいるのに「少しも読まない」に見える
const SEND_BUFFER: u32 = 256 * 1024;
/// ディスクに1回で読み書きする量
const WRITE_BYTES: usize = 256 * 1024;
const READ_BYTES: i64 = 128 * 1024;
/// 大きなファイルを渡している間も、これだけ渡すごとに、まだ見えるものかを見直す
const RECHECK_BYTES: i64 = PART_BYTES;

struct Server {
    worker: Worker<App>,
    /// 鍵を確かめるだけの、読むだけのスレッド。重い仕事の間も、鍵のない相手をすぐに断り、登録済みの端末をすぐに席へ通す
    keys: Worker<Db>,
    /// このサーバーの目印
    id: String,
    disk: Arc<Disk>,
    budget: Budget,
    /// データベースの場所
    db: String,
    /// 片づけは1つずつ。古い一覧で、消したあとに届き直した同じ名前のものを消さないように
    tidying: Mutex<()>,
}

/// ディスクの読み書きなど、待たされる仕事を、別のスレッドでする
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, Failed> {
    spawn_blocking(work).await.map_err(|_| Failed("panic".into()))
}
fn disk_failed(e: io::Error) -> Failed {
    Failed(Error::from(e).kind())
}
/// 捨てるときにディスクを待つことがあるものを、別のスレッドで捨てる
struct Aside<T: Send + 'static>(Option<T>);
impl<T: Send + 'static> Drop for Aside<T> {
    fn drop(&mut self) {
        if let (Some(held), Ok(runtime)) = (self.0.take(), Handle::try_current()) {
            runtime.spawn_blocking(move || drop(held));
        }
    }
}

impl Server {
    async fn tidy(&self) -> Result<(), Failed> {
        let _one = self.tidying.lock().await;
        if self.worker.run(Lane::Own, |app| app.dropping()).await? {
            // 順番を取れたら、`waiting drop` は途中で止まっている。取れなければ、まだ消している
            let db = self.db.clone();
            let alone = blocking(move || alone_now(&db)).await?.map_err(disk_failed)?;
            if alone.is_some() {
                self.worker.run(Lane::Own, |app| app.take_over()).await?;
            }
        }
        let (due, now) = self.worker.run(Lane::Own, |app| Ok((app.due()?, app.now()))).await?;
        if due.is_empty() {
            return Ok(());
        }
        let disk = self.disk.clone();
        let (gone, kept, failed) = blocking(move || tidy(&disk, due, now)).await?;
        if !failed.is_empty() {
            log::expire_failed(&failed);
        }
        self.worker.run(Lane::Own, move |app| app.removed(&gone, &kept)).await
    }
    /// 変更を入れたあと、返事の前に、ディスクですること。now は、変更を入れた時刻
    async fn settle(&self, reply: Reply, now: i64) -> Result<Reply, Failed> {
        if !reply.used.is_empty() {
            let (disk, used) = (self.disk.clone(), reply.used.clone());
            blocking(move || used.iter().try_for_each(|name| disk.touch(name, now))).await?.map_err(disk_failed)?;
        }
        if reply.tidy {
            self.tidy().await?;
        }
        Ok(reply)
    }
}

enum Unread {
    TooLarge,
    /// 途中で切れた
    Broken,
    /// しばらく何も届かなかった
    Slow,
    /// この端末か、全部の端末で、メモリに持つ量が多すぎる
    Busy,
}

/// 次に届いた分。終わりなら None
async fn next(body: &mut Incoming) -> Result<Option<Bytes>, Unread> {
    loop {
        match timeout(SILENT, body.frame()).await {
            Err(_) => return Err(Unread::Slow),
            Ok(None) => return Ok(None),
            Ok(Some(Err(_))) => return Err(Unread::Broken),
            Ok(Some(Ok(frame))) => {
                if let Ok(chunk) = frame.into_data() {
                    return Ok(Some(chunk));
                }
            }
        }
    }
}
/// 小さい本文を、全部受け取る。claim があれば、持っている量を数える
async fn read_all(body: &mut Incoming, declared: Option<u64>, limit: usize, mut claim: Option<&mut Claim>) -> Result<Vec<u8>, Unread> {
    if declared.is_some_and(|n| n > limit as u64) {
        return Err(Unread::TooLarge);
    }
    let mut out = Vec::new();
    while let Some(chunk) = next(body).await? {
        if out.len() + chunk.len() > limit {
            return Err(Unread::TooLarge);
        }
        if claim.as_mut().is_some_and(|c| !c.grow(chunk.len())) {
            return Err(Unread::Busy);
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// 「http://…」の形で来たものや、? が付いたものは、知らない道として扱う
fn route(req: &Request<Incoming>) -> &str {
    let uri = req.uri();
    if uri.scheme().is_none() && uri.query().is_none() { uri.path() } else { "" }
}
fn text(headers: &HeaderMap, name: impl hyper::header::AsHeaderName) -> Option<String> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_owned)
}
fn number(headers: &HeaderMap, name: impl hyper::header::AsHeaderName) -> Option<i64> {
    text(headers, name).filter(|s| s.bytes().all(|b| b.is_ascii_digit()))?.parse().ok()
}
/// ファイルを指す見出し。URL に入れないのは、途中の機械の記録に ID を残さないため
fn file_headers(headers: &HeaderMap) -> Option<(Key, String)> {
    let key = file_key(text(headers, "x-group"), text(headers, "x-file"))?;
    Some((key, text(headers, "x-hash").filter(|h| is_hash(h))?))
}

enum Answer {
    Json(Reply, Option<Claim>),
    File { body: Outgoing, status: u16, headers: Vec<(&'static str, String)> },
}
impl From<Reply> for Answer {
    fn from(reply: Reply) -> Answer {
        Answer::Json(reply, None)
    }
}

/// 本文を最後まで読んだら、read を true にする
async fn respond(server: &Arc<Server>, seat: &Arc<Seat>, req: &mut Request<Incoming>, read: &mut bool) -> Result<Answer, Failed> {
    if req.version() == Version::HTTP_11 && !req.headers().contains_key(HOST) {
        return Ok(Reply::new(400, String::new()).into());
    }
    let route = route(req).to_owned();
    let authorization = text(req.headers(), AUTHORIZATION);
    let declared = req.headers().get(CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse().ok());
    let post = req.method() == Method::POST;

    if post && route == REGISTER {
        seat.unknown();
        let body = match timeout(REGISTERING, read_all(req.body_mut(), declared, REGISTER_BYTES, None)).await {
            Ok(Ok(body)) => body,
            Err(_) | Ok(Err(Unread::Slow)) => return Ok(Reply::new(408, String::new()).into()),
            // 読めなかった登録は、番号が違うときと同じ返事にする
            Ok(Err(_)) => return Ok(Reply::unauthorized().into()),
        };
        *read = true;
        let seat = seat.clone();
        let register = move |app: &mut App| {
            // 切られていたら、番号を使わない
            if !seat.register() {
                return Ok(Reply::unauthorized());
            }
            let reply = app.respond(&route, None, &body);
            if !reply.as_ref().is_ok_and(|r| r.status == 200) {
                seat.unknown();
            }
            reply
        };
        return Ok(server.worker.run(Lane::New, register).await?.into());
    }

    let key = authorization.clone();
    let Some(me) = server.keys.run(Lane::Own, move |db| caller(db, key.as_deref())).await? else {
        seat.unknown();
        return Ok(Reply::unauthorized().into());
    };
    if !seat.known(&me) {
        return Ok(Reply::error(503, "busy").into());
    }
    if req.method() == Method::GET && route == FILE_GET {
        return send_file(server, &me, req.headers(), authorization).await;
    }
    if !post {
        return Ok(Reply::not_found().into());
    }
    if route == FILE_PART {
        return Ok(receive_part(server, req, read, &me, authorization).await?.into());
    }
    let mut claim = server.budget.claim(&me);
    let body = match read_all(req.body_mut(), declared, BODY_BYTES, Some(&mut claim)).await {
        Ok(body) => {
            *read = true;
            body
        }
        Err(Unread::Slow) => return Ok(Reply::new(408, String::new()).into()),
        Err(Unread::TooLarge) => return Ok(Reply::too_large().into()),
        Err(Unread::Busy) => return Ok(Reply::error(503, "busy").into()),
        Err(Unread::Broken) => Vec::new(),
    };
    // 相手が切ると、まだ始めていない仕事は、本文と席ごと消える。始めた仕事は、ディスクですることまで済ませ、席もそれまで持つ
    let (lane, held, desk) = (Lane::Person(me.person.clone()), seat.clone(), server.clone());
    let reply = if route == FILE_FINISH {
        let start = move |app: &mut App| {
            let _claim = claim;
            Ok((app.finish_start(authorization.as_deref(), &body)?, app.now()))
        };
        let then = async move |(planned, now): (Next<Plan>, i64)| {
            let _held = held;
            let reply = match planned {
                Ok(plan) => finish(&desk, plan, now).await?,
                Err(reply) => reply,
            };
            desk.settle(reply, now).await
        };
        server.worker.run_then(lane, start, then).await?
    } else {
        let work = move |app: &mut App| {
            let _claim = claim;
            Ok((app.respond(&route, authorization.as_deref(), &body)?, app.now()))
        };
        let then = async move |(reply, now): (Reply, i64)| {
            let _held = held;
            desk.settle(reply, now).await
        };
        server.worker.run_then(lane, work, then).await?
    };
    // 変更はもう入っている。返事だけを断っても、端末が同じものを送り直せば、同じ結果になる
    let mut claim = server.budget.claim(&me);
    if !claim.grow(reply.body.len()) {
        return Ok(Reply::error(503, "busy").into());
    }
    Ok(Answer::Json(reply, Some(claim)))
}

// ---- ファイルを受け取る ----

/// 1つの部分を受け取る。中身を確認し、ディスクへ書き切り、そのあとでデータベースに書いてから、返事をする
async fn receive_part(
    server: &Arc<Server>,
    req: &mut Request<Incoming>,
    read: &mut bool,
    me: &Caller,
    authorization: Option<String>,
) -> Result<Reply, Failed> {
    let headers = req.headers();
    let (Some((key, hash)), Some(part), Some(len)) = (file_headers(headers), number(headers, "x-part"), number(headers, CONTENT_LENGTH))
    else {
        return Ok(Reply::bad_request());
    };
    let (disk, name) = (server.disk.clone(), format!("{}/{}/{}/{part}", me.person, key.group, key.id));
    // 届いていないかを見る前に、順番を取る。逆だと、記録が済んだばかりの部分に上書きすることがある
    let Some(turn) = blocking(move || disk.turn(name)).await? else { return Ok(Reply::busy()) };
    let turn = Aside(Some(turn));
    let expected = hash.clone();
    let lane = Lane::Person(me.person.clone());
    let begun = server.worker.run(lane.clone(), move |app| app.part_start(authorization.as_deref(), &key, part, len, &expected));
    let (n, name, offset) = match begun.await? {
        Ok(place) => place,
        Err(reply) => return Ok(reply),
    };

    let stopped = |e: Stopped| match e {
        Stopped::Taken => Ok(Reply::busy()),
        Stopped::Differs => Ok(Reply::differs()),
        Stopped::Disk(e) if matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded) => Ok(Reply::full()),
        Stopped::Disk(e) => Err(disk_failed(e)),
    };
    let mut writer = match blocking(move || {
        let mut turn = turn;
        turn.0.take().map(|turn| turn.start(&name, offset))
    })
    .await?
    {
        Some(Ok(writer)) => Aside(Some(writer)),
        Some(Err(e)) => return stopped(Stopped::Disk(e)),
        None => return Ok(Reply::busy()),
    };
    let mut claim = server.budget.claim(me);
    if !claim.grow(WRITE_BYTES.min(usize::try_from(len).unwrap_or(WRITE_BYTES))) {
        return Ok(Reply::error(503, "busy"));
    }
    let mut buffer = Vec::with_capacity(WRITE_BYTES);
    loop {
        let chunk = match next(req.body_mut()).await {
            Ok(chunk) => chunk,
            Err(Unread::Slow) => return Ok(Reply::new(408, String::new())),
            Err(_) => return Ok(Reply::bad_request()),
        };
        let last = chunk.is_none();
        buffer.extend_from_slice(&chunk.unwrap_or_default());
        if buffer.len() < WRITE_BYTES && !last {
            continue;
        }
        let done = blocking(move || {
            let mut writer = writer;
            let done = writer.0.as_mut().map_or(Err(Stopped::Taken), |w| w.write(&buffer));
            buffer.clear();
            done.map(|()| (writer, buffer))
        })
        .await?;
        (writer, buffer) = match done {
            Ok(next) => next,
            Err(e) => return stopped(e),
        };
        if last {
            break;
        }
    }
    *read = true;
    let expected = hash.clone();
    let sealed = blocking(move || {
        let mut writer = writer;
        writer.0.take().map_or(Err(Stopped::Taken), |w| w.seal(&expected))
    });
    let _sealed = match sealed.await? {
        Ok(turn) => Aside(Some(turn)),
        Err(e) => return stopped(e),
    };
    server.worker.run(lane, move |app| app.part_done(n, part, &hash)).await
}

/// 全部届いたファイルを「預かった」にする
async fn finish(server: &Server, plan: Plan, now: i64) -> Result<Reply, Failed> {
    let (disk, moving) = (server.disk.clone(), plan.clone());
    let moved = blocking(move || disk.complete(&moving.from, &moving.to, moving.size, now)).await?.map_err(disk_failed)?;
    server.worker.run(Lane::Own, move |app| app.finish_done(&plan, moved)).await
}

// ---- ファイルを渡す ----

/// Range の読み方。読めないものや、2つ以上のものは、ないことにして全部を返す（None）。範囲の外なら Err
fn range(header: Option<&str>, size: i64) -> Result<Option<(i64, i64)>, ()> {
    let read = || {
        let (from, to) = header?.strip_prefix("bytes=")?.split_once('-')?;
        let number = |s: &str| -> Option<Option<i64>> {
            match s {
                "" => Some(None),
                // 桁が多すぎる数は、とても大きい数として扱う
                _ if s.bytes().all(|b| b.is_ascii_digit()) => Some(Some(s.parse().unwrap_or(i64::MAX - 1))),
                _ => None,
            }
        };
        match (number(from)?, number(to)?) {
            (Some(from), None) => Some((from, size)),
            (Some(from), Some(to)) if from <= to => Some((from, size.min(to + 1))),
            // 最後の n バイト
            (None, Some(last)) => Some((if last == 0 { size } else { (size - last).max(0) }, size)),
            _ => None,
        }
    };
    match read() {
        Some((from, _)) if from >= size => Err(()),
        found => Ok(found),
    }
}

async fn send_file(server: &Arc<Server>, me: &Caller, headers: &HeaderMap, authorization: Option<String>) -> Result<Answer, Failed> {
    let Some((key, hash)) = file_headers(headers) else { return Ok(Reply::not_found().into()) };
    let look = Look { key, hash, authorization, lane: Lane::Person(me.person.clone()) };
    let found = match look.look(server).await? {
        Ok(found) => found,
        Err(reply) => return Ok(reply.into()),
    };
    let (disk, size) = (server.disk.clone(), found.size);
    let file = match blocking(move || disk.read(&found.name)).await? {
        Ok(file) => file,
        // 見てから開くまでの間に、期限が来て消えた
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Reply::not_found().into()),
        Err(e) => return Err(disk_failed(e)),
    };

    let tag = format!("\"{}\"", look.hash);
    let ranged = text(headers, RANGE).filter(|_| text(headers, IF_RANGE).is_none_or(|t| t == tag));
    let mut out = vec![
        ("accept-ranges", "bytes".into()),
        ("etag", tag),
        // ブラウザが、ページやスクリプトとして開かないようにする
        ("content-type", "application/octet-stream".into()),
        ("content-disposition", "attachment".into()),
        ("content-security-policy", "sandbox; default-src 'none'".into()),
        ("cross-origin-resource-policy", "same-origin".into()),
    ];
    let (status, from, to) = match range(ranged.as_deref(), size) {
        Ok(None) => (200, 0, size),
        Ok(Some((from, to))) => {
            out.push(("content-range", format!("bytes {from}-{}/{size}", to - 1)));
            (206, from, to)
        }
        Err(()) => {
            out.push(("content-range", format!("bytes */{size}")));
            (416, 0, 0)
        }
    };
    let (chunks, body) = mpsc::channel(1);
    // 読んでいる分、待っている分、送っている分
    let mut claim = server.budget.claim(me);
    if !claim.grow(usize::try_from((3 * READ_BYTES).min(to - from)).unwrap_or(0)) {
        return Ok(Reply::error(503, "busy").into());
    }
    if from < to {
        tokio::spawn(read_file(server.clone(), look, Arc::new(file), from, to, chunks, claim));
    }
    Ok(Answer::File { body: Outgoing::File { chunks: body, left: (to - from).unsigned_abs() }, status, headers: out })
}
struct Look {
    key: Key,
    hash: String,
    authorization: Option<String>,
    lane: Lane,
}
impl Look {
    async fn look(&self, server: &Server) -> Result<Next<crate::files::Found>, Failed> {
        let (key, hash, authorization) = (self.key.clone(), self.hash.clone(), self.authorization.clone());
        server.worker.run(self.lane.clone(), move |app| app.file(authorization.as_deref(), &key, &hash)).await
    }
}
/// 相手が読む速さに合わせて、少しずつ読む。相手が切ると、送り先がなくなって終わる
async fn read_file(
    server: Arc<Server>,
    look: Look,
    file: Arc<File>,
    from: i64,
    to: i64,
    chunks: mpsc::Sender<io::Result<Bytes>>,
    _claim: Claim,
) {
    let mut at = from;
    let mut checked = from;
    while at < to {
        if at - checked >= RECHECK_BYTES {
            // 渡している間に「自分だけ」に戻したか、端末を外した
            let seen = tokio::select! {
                seen = look.look(&server) => seen,
                () = chunks.closed() => return,
            };
            if !matches!(seen, Ok(Ok(_))) {
                let _ = chunks.send(Err(io::ErrorKind::PermissionDenied.into())).await;
                return;
            }
            checked = at;
        }
        let size = READ_BYTES.min(to - at);
        let reading = file.clone();
        let read = blocking(move || read_at(&reading, at, usize::try_from(size).unwrap_or(0))).await;
        let chunk = read.unwrap_or_else(|_| Err(io::ErrorKind::Other.into()));
        if let Err(e) = &chunk {
            log::error(&Error::Disk(e.kind()).kind());
        }
        let failed = chunk.is_err();
        if chunks.send(chunk.map(Bytes::from)).await.is_err() || failed {
            return;
        }
        at += size;
    }
}

/// 返事の本文
enum Outgoing {
    Whole(Option<Bytes>),
    File { chunks: mpsc::Receiver<io::Result<Bytes>>, left: u64 },
}
impl Body for Outgoing {
    type Data = Bytes;
    type Error = io::Error;
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        match &mut *self {
            Outgoing::Whole(body) => Poll::Ready(body.take().map(|b| Ok(Frame::data(b)))),
            Outgoing::File { left: 0, .. } => Poll::Ready(None),
            Outgoing::File { chunks, left } => chunks.poll_recv(cx).map(|chunk| {
                // 途中で終わったら、短いファイルに見えないように、接続ごと失敗させる
                let chunk = chunk.unwrap_or_else(|| Err(io::ErrorKind::UnexpectedEof.into()));
                Some(chunk.map(|b| {
                    *left = left.saturating_sub(b.len() as u64);
                    Frame::data(b)
                }))
            }),
        }
    }
    fn is_end_stream(&self) -> bool {
        self.size_hint().exact() == Some(0)
    }
    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(match self {
            Outgoing::Whole(body) => body.as_ref().map_or(0, |b| b.len() as u64),
            Outgoing::File { left, .. } => *left,
        })
    }
}

// ---- 接続 ----

/// 断った本文の残りを、少しの間だけ読み捨てる。すぐに切ると、送っている途中の相手に、断った返事が届かない
async fn discard(mut body: Incoming) {
    let _ = timeout(CLOSING, async {
        let mut left = 2 * BODY_BYTES;
        while let Some(Ok(frame)) = body.frame().await {
            let size = frame.data_ref().map_or(0, Bytes::len);
            let Some(rest) = left.checked_sub(size) else { break };
            left = rest;
        }
    })
    .await;
}

async fn serve(server: Arc<Server>, seat: Arc<Seat>, mut req: Request<Incoming>) -> Result<Response<Outgoing>, Infallible> {
    let started = Instant::now();
    let mut read = req.body().is_end_stream();
    let answer = respond(&server, &seat, &mut req, &mut read).await.unwrap_or_else(|Failed(kind)| {
        log::error(&kind);
        Reply::internal().into()
    });
    let known = ROUTES.into_iter().find(|known| *known == route(&req));
    let (status, body, more) = match answer {
        Answer::Json(reply, claim) => {
            let body = reply.body.into_bytes();
            let body = match claim {
                Some(claim) => counted(body, claim),
                None => Bytes::from(body),
            };
            let mut more = vec![("content-type", "application/json; charset=utf-8".into())];
            // 端末が、「外された」のか「サーバーが作り直された」のかを見分けるのに使う。だれにでも同じ値を返す
            if reply.status == 401 {
                more.push(("x-eiscloud", server.id.clone()));
            }
            (reply.status, Outgoing::Whole(Some(body)), more)
        }
        Answer::File { body, status, headers } => (status, body, headers),
    };
    if status == 507 {
        match server.worker.run(Lane::Own, |app| Ok((app.used()?, app.waiting()?))).await {
            Ok(((used, limit), waiting)) => log::full(used, limit, &waiting),
            Err(Failed(kind)) => log::error(&kind),
        }
    }
    log::request(known.unwrap_or("other"), status, (started.elapsed().as_micros() + 500) / 1000);

    let mut res = Response::new(body);
    *res.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let headers = res.headers_mut();
    for (name, value) in more {
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.insert(HeaderName::from_static(name), value);
        }
    }
    headers.insert("cache-control", HeaderValue::from_static("no-store"));
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    // 本文を読み切らずに断ったときに、残りを次のリクエストと取り違えないようにする
    if !read {
        headers.insert(CONNECTION, HeaderValue::from_static("close"));
        tokio::spawn(discard(req.into_body()));
    }
    Ok(res)
}

/// leave が返ったら、席はもうほかの接続に渡っている
async fn connection(stream: TcpStream, server: Arc<Server>, seat: Seat, leave: oneshot::Receiver<()>, mut stop: watch::Receiver<bool>) {
    let _ = stream.set_nodelay(true);
    let seat = Arc::new(seat);
    // 相手が切ったことには、返事を待つ間も気づく（half_close を使わない）。待っている仕事は、列から消える
    let service = service_fn(|req| serve(server.clone(), seat.clone(), req));
    let conn = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADERS)
        .max_buf_size(HEADER_BYTES)
        .serve_connection(TokioIo::new(Patient::new(stream)), service);
    tokio::pin!(conn);
    tokio::select! {
        _ = conn.as_mut() => return,
        _ = leave => return,
        _ = stop.changed() => conn.as_mut().graceful_shutdown(),
    }
    let _ = conn.await;
}

async fn listen(host: &str, port: u16) -> io::Result<TcpListener> {
    let mut failed = io::Error::from(io::ErrorKind::AddrNotAvailable);
    for at in lookup_host((host, port)).await? {
        let open = || {
            let socket = if at.is_ipv4() { TcpSocket::new_v4()? } else { TcpSocket::new_v6()? };
            socket.set_reuseaddr(true)?;
            // 受けた接続にも引き継がれる
            socket.set_send_buffer_size(SEND_BUFFER)?;
            socket.bind(at)?;
            socket.listen(1024)
        };
        match open() {
            Ok(listener) => return Ok(listener),
            Err(e) => failed = e,
        }
    }
    Err(failed)
}

/// stop が終わるまで動かす。待ち受けに成功してからデータベースを開くので、二重に起動しても、動いているほうの世代を変えない
pub async fn run(db: String, files: Files, host: &str, port: u16, stop: impl Future<Output = ()>) -> Result<(), String> {
    let listener = listen(host, port).await.map_err(|e| format!("待ち受けられません（{:?}）", e.kind()))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let path = db.clone();
    let (worker, thread) = Worker::start("db", move || {
        let _alone = alone(&path, log::waiting)?;
        App::open(&path, files, Box::new(Real))
    })
    .map_err(|e| e.to_string())?;
    let worker = worker.map_err(|e| format!("データベースを開けません（{}）", e.kind()))?;
    let path = db.clone();
    let (keys, keys_thread) = Worker::start("keys", move || Db::open_reader(&path)).map_err(|e| e.to_string())?;
    let keys = keys.map_err(|e| format!("データベースを開けません（{}）", e.kind()))?;
    let failed = |Failed(kind)| format!("データベースを使えません（{kind}）");
    let (disk, id) = worker.run(Lane::Own, |app| Ok((app.disk.clone(), app.room.id().to_owned()))).await.map_err(failed)?;
    let server = Arc::new(Server { worker, keys, id, disk, db, budget: Budget::default(), tidying: Mutex::default() });
    server.tidy().await.map_err(failed)?;
    log::listening(port);

    let (stopping, stopped) = watch::channel(false);
    let (seats, mut closed) = Seats::new();
    let accept = async {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                // 開ける数の上限に当たったなど。空くのを待つ
                sleep(Duration::from_millis(100)).await;
                continue;
            };
            // 接続が終わると、panic した場合も、席が返る
            let (seat, leave) = seats.sit();
            tokio::spawn(connection(stream, server.clone(), seat, leave, stopped.clone()));
            // まとめて来ても、来た接続が鍵を見せる番を、先に回す。見せる前に、次の接続に席を取られないように
            yield_now().await;
        }
    };
    let sweep = async {
        let mut every = interval(SWEEP);
        every.tick().await; // はじめの1回は、すぐに来る。開いたときに済ませてある
        loop {
            every.tick().await;
            let swept = async {
                server.worker.run(Lane::Own, |app| app.sweep()).await?;
                server.tidy().await
            };
            if let Err(Failed(kind)) = swept.await {
                log::error(&kind);
            }
        }
    };
    // 外した端末は、外す前からの接続で席とメモリを持ち続けられる。コマンドで外すこともあるので、データベースを見る。
    // 2回続けてなければ切る。自分を外した端末に、その返事が届く間を置く
    let leave = async {
        let mut before = BTreeSet::new();
        loop {
            sleep(PRESENT).await;
            let devices = seats.devices();
            if devices.is_empty() {
                before.clear();
                continue;
            }
            // 読めなければ、次の回に見る
            let Ok(gone) = server.keys.run(Lane::Own, |db| accounts::removed(db, devices)).await else { continue };
            seats.leave(&gone.intersection(&before).cloned().collect());
            before = gone;
        }
    };
    tokio::select! {
        () = stop => {}
        () = leave => {}
        () = accept => {}
        () = sweep => {}
    }

    drop(listener);
    let _ = stopping.send(true);
    drop(seats);
    let _ = timeout(CLOSING, closed.recv()).await;
    // 残った接続が server を持っていなければ、データベースを閉じ終えるまで待つ。書く側を、あとに閉じる
    if let Some(Server { worker, keys, .. }) = Arc::into_inner(server) {
        drop(keys);
        let _ = keys_thread.join();
        drop(worker);
        let _ = thread.join();
    }
    Ok(())
}

/// SIGINT か SIGTERM が来るまで待つ
pub async fn signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let wait = async |kind| match signal(kind) {
        Ok(mut s) => drop(s.recv().await),
        Err(_) => pending().await,
    };
    tokio::select! {
        () = wait(SignalKind::interrupt()) => {}
        () = wait(SignalKind::terminate()) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::range;

    #[test]
    fn 範囲の読み方() {
        for (header, want) in [
            ("bytes=0-", Ok(Some((0, 10)))),
            ("bytes=3-5", Ok(Some((3, 6)))),
            ("bytes=9-9", Ok(Some((9, 10)))),
            ("bytes=5-99", Ok(Some((5, 10)))),
            ("bytes=5-99999999999999999999999", Ok(Some((5, 10)))),
            ("bytes=-3", Ok(Some((7, 10)))),
            ("bytes=-99", Ok(Some((0, 10)))),
            ("bytes=10-", Err(())),
            ("bytes=99999999999999999999999-", Err(())),
            ("bytes=-0", Err(())),
            // 読めないものは、ないことにする
            ("bytes=5-3", Ok(None)),
            ("bytes=-", Ok(None)),
            ("bytes=", Ok(None)),
            ("bytes=0-1,3-4", Ok(None)),
            ("bytes=--5", Ok(None)),
            ("bytes=+1-2", Ok(None)),
            ("bytes= 1-2", Ok(None)),
            ("items=0-1", Ok(None)),
            ("0-1", Ok(None)),
        ] {
            assert_eq!(range(Some(header), 10), want, "{header}");
        }
        assert_eq!(range(None, 10), Ok(None));
        assert_eq!(range(None, 0), Ok(None));
        assert_eq!(range(Some("bytes=0-"), 0), Err(()));
    }
}
