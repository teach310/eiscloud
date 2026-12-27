//! HTTP の窓口。本文は届いた分ずつ受け取れる作りにしてある（大きなファイルを、メモリに丸ごと載せずに流せるように）

use std::convert::Infallible;
use std::future::pending;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Full};
use hyper::body::{Body as _, Bytes, Incoming};
use hyper::header::{AUTHORIZATION, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Version};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::{interval, sleep, timeout};

use crate::app::{App, REGISTER, ROUTES, Reply};
use crate::db::Real;
use crate::log;
use crate::protocol::BODY_BYTES;
use crate::worker::{Failed, Worker};

const SWEEP: Duration = Duration::from_secs(60 * 60);
const REGISTER_BYTES: usize = 4096;
/// 見出しと本文が届くのを待つ長さ
const HEADERS: Duration = Duration::from_secs(10);
const REQUEST: Duration = Duration::from_secs(60);
/// 止めるときに、途中の返事を待つ長さ
const CLOSING: Duration = Duration::from_secs(5);
/// 見出し全部の大きさの上限。1つの接続が使うメモリの上限にもなる
const HEADER_BYTES: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 200;

enum Unread {
    TooLarge,
    /// 途中で切れた
    Broken,
    /// 時間がかかりすぎた
    Slow,
}

/// 小さい本文を、全部受け取る
async fn read_all(body: &mut Incoming, declared: Option<u64>, limit: usize) -> Result<Vec<u8>, Unread> {
    if declared.is_some_and(|n| n > limit as u64) {
        return Err(Unread::TooLarge);
    }
    let read = async {
        let mut out = Vec::new();
        while let Some(frame) = body.frame().await {
            let Ok(chunk) = frame.map_err(|_| Unread::Broken)?.into_data() else { continue };
            if out.len() + chunk.len() > limit {
                return Err(Unread::TooLarge);
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    };
    timeout(REQUEST, read).await.unwrap_or(Err(Unread::Slow))
}

/// 「http://…」の形で来たものや、? が付いたものは、知らない道として扱う
fn route(req: &Request<Incoming>) -> &str {
    let uri = req.uri();
    if uri.scheme().is_none() && uri.query().is_none() { uri.path() } else { "" }
}

/// 本文を最後まで読んだら、read を true にする
async fn respond(worker: &Worker, req: &mut Request<Incoming>, read: &mut bool) -> Result<Reply, Failed> {
    if req.version() == Version::HTTP_11 && !req.headers().contains_key(HOST) {
        return Ok(Reply { status: 400, body: String::new() });
    }
    let route = route(req).to_owned();
    let authorization = req.headers().get(AUTHORIZATION).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let declared = req.headers().get(CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse().ok());
    let post = req.method() == Method::POST;

    let registering = post && route == REGISTER;
    if !registering {
        let key = authorization.clone();
        if worker.run(move |app| app.caller(key.as_deref())).await?.is_none() {
            return Ok(Reply::unauthorized());
        }
        if !post {
            return Ok(Reply::not_found());
        }
    }
    let limit = if registering { REGISTER_BYTES } else { BODY_BYTES };
    let body = match read_all(req.body_mut(), declared, limit).await {
        Ok(body) => {
            *read = true;
            body
        }
        Err(Unread::Slow) => return Ok(Reply { status: 408, body: String::new() }),
        // 読めなかった登録は、番号が違うときと同じ返事にする
        Err(_) if registering => return Ok(Reply::unauthorized()),
        Err(Unread::TooLarge) => return Ok(Reply::too_large()),
        Err(Unread::Broken) => Vec::new(),
    };
    worker.run(move |app| app.respond(&route, authorization.as_deref(), &body)).await
}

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

async fn serve(worker: Arc<Worker>, mut req: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    let started = Instant::now();
    let mut read = req.body().is_end_stream();
    let reply = respond(&worker, &mut req, &mut read).await.unwrap_or_else(|Failed(kind)| {
        log::error(&kind);
        Reply::internal()
    });
    let known = ROUTES.into_iter().find(|known| *known == route(&req));
    log::request(known.unwrap_or("other"), reply.status, (started.elapsed().as_micros() + 500) / 1000);

    let mut res = Response::new(Full::new(Bytes::from(reply.body)));
    *res.status_mut() = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let headers = res.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    headers.insert("cache-control", HeaderValue::from_static("no-store"));
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    // 本文を読み切らずに断ったときに、残りを次のリクエストと取り違えないようにする
    if !read {
        headers.insert(CONNECTION, HeaderValue::from_static("close"));
        tokio::spawn(discard(req.into_body()));
    }
    Ok(res)
}

async fn connection(stream: TcpStream, worker: Arc<Worker>, mut stop: watch::Receiver<bool>) {
    let _ = stream.set_nodelay(true);
    let service = service_fn(|req| serve(worker.clone(), req));
    let conn = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADERS)
        .max_buf_size(HEADER_BYTES)
        .half_close(true)
        .serve_connection(TokioIo::new(stream), service);
    tokio::pin!(conn);
    tokio::select! {
        _ = conn.as_mut() => return,
        _ = stop.changed() => conn.as_mut().graceful_shutdown(),
    }
    let _ = conn.await;
}

/// stop が終わるまで動かす。待ち受けに成功してからデータベースを開くので、二重に起動しても、動いているほうの世代を変えない
pub async fn run(db: String, host: &str, port: u16, stop: impl Future<Output = ()>) -> Result<(), String> {
    let listener = TcpListener::bind((host, port)).await.map_err(|e| format!("待ち受けられません（{:?}）", e.kind()))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let (worker, thread) = Worker::start(move || App::open(&db, Box::new(Real))).map_err(|e| e.to_string())?;
    let worker = Arc::new(worker.map_err(|e| format!("データベースを開けません（{}）", e.kind()))?);
    log::listening(port);

    let (stopping, stopped) = watch::channel(false);
    let open = Arc::new(AtomicUsize::new(0));
    let accept = async {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                // 開ける数の上限に当たったなど。空くのを待つ
                sleep(Duration::from_millis(100)).await;
                continue;
            };
            if open.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                continue;
            }
            open.fetch_add(1, Ordering::Relaxed);
            let (worker, stopped, open) = (worker.clone(), stopped.clone(), open.clone());
            tokio::spawn(async move {
                connection(stream, worker, stopped).await;
                open.fetch_sub(1, Ordering::Relaxed);
            });
        }
    };
    let sweep = async {
        let mut every = interval(SWEEP);
        every.tick().await; // はじめの1回は、すぐに来る。開いたときに済ませてある
        loop {
            every.tick().await;
            if let Err(Failed(kind)) = worker.run(|app| app.sweep()).await {
                log::error(&kind);
            }
        }
    };
    tokio::select! {
        () = stop => {}
        () = accept => {}
        () = sweep => {}
    }

    drop(listener);
    let _ = stopping.send(true);
    let _ = timeout(CLOSING, async {
        while open.load(Ordering::Relaxed) > 0 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    // 残った接続が worker を持っていなければ、データベースを閉じ終えるまで待つ
    if Arc::into_inner(worker).is_some() {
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
