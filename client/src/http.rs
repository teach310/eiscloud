//! 本物の通信（http/1.1。ほかの機械とは TLS 1.3 で暗号にする）と、本物の時計、乱数、別のスレッド。tokio の、1つのスレッドで動く実行環境の中で使う。
//!
//! 1回のやりとりごとに、つなぎ直す。何もしていない間は、サーバーの接続を1つも占めない

use std::cell::Cell;
use std::future::poll_fn;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use http_body_util::BodyExt as _;
use hyper::body::{Body as HttpBody, Bytes, Frame, SizeHint};
use hyper::client::conn::http1::{self, Connection, SendRequest};
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HOST, HeaderValue, RANGE};
use hyper::{Request, Response, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use rustls::client::Resumption;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpSocket, TcpStream, lookup_host};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_rustls::TlsConnector;

use crate::bodies::{Body, CHUNK};
use crate::outside::{Incoming, Later, Net, Offline, Outside, PartInfo, Received, Reply, Wanted, clock, entropy};

/// 少しも進まない時間の上限。全体の長さでは切らない。遅い回線で、大きいものを送れなくなるため
const SILENT: Duration = Duration::from_secs(60);
/// 1つの名前にアドレスがいくつもあるとき、つながらなければ次へ移るまで
const NEXT: Duration = Duration::from_secs(5);
/// OS に預ける、送りかけの量。多いと、もう OS に渡したのに届いていない分が増え、遅いだけの回線を、止まっていると間違える
const SENDING: u32 = 256 * 1024;
/// 読み書きのために、1つの接続が持つ量
const BUFFER: usize = 128 * 1024;
/// JSON の返事の大きさの上限。サーバーが1台の端末のために持つ量と同じ
const REPLY_BYTES: usize = 8 * 1024 * 1024;

/// 本物の時計、乱数、別のスレッド
pub struct System;
impl Outside for System {
    fn now(&self) -> i64 {
        clock()
    }
    fn random(&self, out: &mut [u8]) {
        entropy(out);
    }
    fn sleep(&self, ms: u64) -> Later<'_, ()> {
        Box::pin(sleep(Duration::from_millis(ms)))
    }
    fn offload(&self, work: Box<dyn FnOnce() + Send>) -> Later<'_, ()> {
        let work = spawn_blocking(work);
        Box::pin(async move { drop(work.await) })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadUrl {
    /// `https://名前` か `http://アドレス:ポート` の形でない
    Invalid,
    /// 暗号にならない http で、ほかの機械につなごうとした。登録の鍵が、途中で読まれる
    Insecure,
}

/// サーバーへの道。ほかの機械とは https だけで、http でつなぐのは同じ機械（127.0.0.0/8 と ::1）だけ
pub struct Http {
    to: To,
    host: HeaderValue,
    /// いつもは SILENT。このファイルの試験だけが、短くする
    silent: Duration,
}
enum To {
    /// 暗号にしない
    Here(SocketAddr),
    /// 相手が、この名前の証明書を持っていることを確かめてから、鍵を送る
    Far { name: String, port: u16, server: ServerName<'static>, tls: TlsConnector },
}
impl Http {
    /// つなぐ先が違えば、ここで断る。http では、名前（localhost など）は別の機械を指すように変えられるので、アドレスだけを受け取る。
    /// https の証明書は、ブラウザが信じるのと同じ認証局（webpki-roots）のものだけを受け取る
    pub fn new(url: &str) -> Result<Http, BadUrl> {
        Http::with_roots(url, RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() })
    }
    /// 自前の認証局だけを信じる。ca は、その証明書（DER）
    pub fn with_ca(url: &str, ca: Vec<u8>) -> Result<Http, BadUrl> {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(ca)).map_err(|_| BadUrl::Invalid)?;
        Http::with_roots(url, roots)
    }
    fn with_roots(url: &str, roots: RootCertStore) -> Result<Http, BadUrl> {
        let uri: Uri = url.parse().map_err(|_| BadUrl::Invalid)?;
        let (Some(scheme @ ("http" | "https")), Some(at), "/", None) = (uri.scheme_str(), uri.authority(), uri.path(), uri.query()) else {
            return Err(BadUrl::Invalid);
        };
        // 利用者の名前や、読めないポートが付いていない
        let port = at.port_u16();
        if port.map_or_else(|| at.host().to_owned(), |p| format!("{}:{p}", at.host())) != at.as_str() {
            return Err(BadUrl::Invalid);
        }
        let host = HeaderValue::from_str(at.as_str()).map_err(|_| BadUrl::Invalid)?;
        let name = at.host().trim_matches(['[', ']']);
        let to = if scheme == "https" {
            let server = ServerName::try_from(name.to_owned()).map_err(|_| BadUrl::Invalid)?;
            To::Far { name: name.into(), port: port.unwrap_or(443), server, tls: tls(roots).ok_or(BadUrl::Invalid)? }
        } else {
            let ip: IpAddr = name.parse().map_err(|_| BadUrl::Insecure)?;
            if !ip.is_loopback() {
                return Err(BadUrl::Insecure);
            }
            To::Here(SocketAddr::new(ip, port.unwrap_or(80)))
        };
        Ok(Http { to, host, silent: SILENT })
    }
    /// つないで、https なら相手を確かめるところまで
    async fn connect(&self, moved: &Rc<Cell<Instant>>) -> Result<Box<dyn Stream>, Offline> {
        let open = async |to: SocketAddr, wait| {
            let socket = if to.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }.map_err(|_| Offline)?;
            let _ = socket.set_send_buffer_size(SENDING);
            let stream = timeout(wait, socket.connect(to)).await.map_err(|_| Offline)?.map_err(|_| Offline)?;
            let _ = stream.set_nodelay(true);
            Ok(Watched { stream, moved: moved.clone() })
        };
        match &self.to {
            To::Here(to) => Ok(Box::new(open(*to, self.silent).await?)),
            To::Far { name, port, server, tls } => {
                let all = timeout(self.silent, lookup_host((name.as_str(), *port))).await.map_err(|_| Offline)?.map_err(|_| Offline)?;
                let mut all = all.peekable();
                while let Some(to) = all.next() {
                    // つながらない道（使えない IPv6 など）で、長く待たない
                    let wait = if all.peek().is_some() { self.silent.min(NEXT) } else { self.silent };
                    if let Ok(stream) = open(to, wait).await {
                        let done = timeout(self.silent, tls.connect(server.clone(), stream)).await.map_err(|_| Offline)?;
                        return Ok(Box::new(done.map_err(|_| Offline)?));
                    }
                }
                Err(Offline)
            }
        }
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        key: Option<&str>,
        headers: &[(&str, &str)],
        body: Sending,
    ) -> Result<Request<Sending>, Offline> {
        let mut req = Request::builder().method(method).uri(path).header(HOST, &self.host);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        if let Some(key) = key {
            let mut key = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| Offline)?;
            key.set_sensitive(true);
            req = req.header(AUTHORIZATION, key);
        }
        req.body(body).map_err(|_| Offline)
    }
    /// 送って、返事のはじめを受け取る。sent には、本文のうち送れた量を渡す
    async fn talk(&self, req: Request<Sending>, sent: &dyn Fn(u64)) -> Result<(Link, Response<hyper::body::Incoming>), Offline> {
        let moved = Rc::new(Cell::new(Instant::now()));
        let io = TokioIo::new(self.connect(&moved).await?);
        let (mut ask, connection) = http1::Builder::new().max_buf_size(BUFFER).handshake(io).await.map_err(|_| Offline)?;
        let read = req.body().read();
        let mut link = Link { connection: Some(Box::pin(connection)), moved, silent: self.silent, _ask: None };
        let mut last = 0;
        let mut reply = pin!(ask.send_request(req));
        let reply = link.drive(poll_fn(|cx| {
            if read.get() > last {
                last = read.get();
                sent(last);
            }
            reply.as_mut().poll(cx)
        }));
        let reply = reply.await?.map_err(|_| Offline)?;
        link._ask = Some(ask);
        Ok((link, reply))
    }
    async fn json(&self, req: Request<Sending>, sent: &dyn Fn(u64)) -> Result<Reply, Offline> {
        let (mut link, reply) = self.talk(req, sent).await?;
        let status = reply.status().as_u16();
        let server = reply.headers().get("x-eiscloud").and_then(|v| v.to_str().ok()).map(str::to_owned);
        let mut body = reply.into_body();
        let mut all = Vec::new();
        while let Some(chunk) = link.next(&mut body).await? {
            if all.len() + chunk.len() > REPLY_BYTES {
                return Ok(Reply { status: 500, body: "{}".into(), server: None });
            }
            all.extend_from_slice(&chunk);
        }
        // 文字として読めない返事は、JSON でないものとして、呼び出し元が「つながらない」にする
        Ok(Reply { status, body: String::from_utf8(all).unwrap_or_default(), server })
    }
}

impl Net for Http {
    fn call<'a>(&'a self, path: &'a str, key: Option<&'a str>, body: String) -> Later<'a, Result<Reply, Offline>> {
        Box::pin(async move {
            let body = Sending::Whole(Some(body.into()));
            self.json(self.request("POST", path, key, &[(CONTENT_TYPE.as_str(), "application/json")], body)?, &|_| ()).await
        })
    }
    fn send<'a>(&'a self, key: &'a str, part: PartInfo<'a>, body: Body, sent: &'a dyn Fn(u64)) -> Later<'a, Result<Reply, Offline>> {
        Box::pin(async move {
            let headers = [
                (CONTENT_TYPE.as_str(), "application/octet-stream"),
                ("x-group", part.group),
                ("x-file", part.id),
                ("x-part", &part.part.to_string()),
                ("x-hash", part.hash),
            ];
            self.json(self.request("POST", "/v1/files/part", Some(key), &headers, Sending::part(body))?, sent).await
        })
    }
    fn receive<'a>(&'a self, key: &'a str, file: Wanted<'a>, from: u64) -> Later<'a, Result<Received, Offline>> {
        Box::pin(async move {
            let range = format!("bytes={from}-");
            let mut headers = vec![("x-group", file.group), ("x-file", file.id), ("x-hash", file.hash)];
            if from > 0 {
                headers.push((RANGE.as_str(), &range));
            }
            let req = self.request("GET", "/v1/files/get", Some(key), &headers, Sending::Whole(None))?;
            let (link, reply) = self.talk(req, &|_| ()).await?;
            let status = reply.status();
            // 続きを頼んだのに、はじめから返ってきたら、使わない
            if status != if from > 0 { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK } {
                return Ok(Received { status: if status.is_success() { 500 } else { status.as_u16() }, body: None });
            }
            Ok(Received { status: 200, body: Some(Box::new(Receiving { link, body: reply.into_body() })) })
        })
    }
}

/// 新しい版（1.3）だけを使う
fn tls(roots: RootCertStore) -> Option<TlsConnector> {
    let mut config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    // 相手は1つだけ
    config.resumption = Resumption::in_memory_sessions(1);
    Some(TlsConnector::from(Arc::new(config)))
}

/// 受け取っている途中のファイル
struct Receiving {
    link: Link,
    body: hyper::body::Incoming,
}
impl Incoming for Receiving {
    fn next(&mut self) -> Later<'_, Result<Option<Vec<u8>>, Offline>> {
        Box::pin(async { Ok(self.link.next(&mut self.body).await?.map(Vec::from)) })
    }
}

/// 暗号にするかどうかによらず、読み書きできるもの
trait Stream: AsyncRead + AsyncWrite + Unpin {}
impl<T: AsyncRead + AsyncWrite + Unpin> Stream for T {}
type Wire = Connection<TokioIo<Box<dyn Stream>>, Sending>;
/// 1つの接続。別の仕事にはせず、待っている間だけ動かす。捨てると、通信もそこで終わる
struct Link {
    /// 終わったら、ない
    connection: Option<Pin<Box<Wire>>>,
    /// 最後に、少しでも送れたか、届いた時
    moved: Rc<Cell<Instant>>,
    silent: Duration,
    /// 捨てると、返事の途中でも、次の頼みを待たずに閉じようとする
    _ask: Option<SendRequest<Sending>>,
}
impl Link {
    async fn next(&mut self, body: &mut hyper::body::Incoming) -> Result<Option<Bytes>, Offline> {
        loop {
            match self.drive(body.frame()).await? {
                None => return Ok(None),
                Some(Err(_)) => return Err(Offline),
                Some(Ok(frame)) => {
                    if let Ok(chunk) = frame.into_data() {
                        return Ok(Some(chunk));
                    }
                }
            }
        }
    }
    /// 接続を動かしながら、work を待つ。しばらく何も進まなければ、つながらないことにする
    async fn drive<T>(&mut self, work: impl Future<Output = T>) -> Result<T, Offline> {
        // 待っていなかった間は、数えない
        self.moved.set(Instant::now());
        let (mut work, mut silent) = (pin!(work), pin!(sleep_until(self.moved.get() + self.silent)));
        poll_fn(|cx| {
            if self.connection.as_mut().is_some_and(|c| c.as_mut().poll(cx).is_ready()) {
                self.connection = None;
            }
            if let Poll::Ready(out) = work.as_mut().poll(cx) {
                return Poll::Ready(Ok(out));
            }
            loop {
                ready!(silent.as_mut().poll(cx));
                let due = self.moved.get() + self.silent;
                if due <= Instant::now() {
                    return Poll::Ready(Err(Offline));
                }
                silent.as_mut().reset(due);
            }
        })
        .await
    }
}

/// 少しでも送れたか届いたら、その時刻を残す
struct Watched {
    stream: TcpStream,
    moved: Rc<Cell<Instant>>,
}
impl Watched {
    fn moved<T>(&self, did: Poll<io::Result<T>>, some: impl FnOnce(&T) -> bool) -> Poll<io::Result<T>> {
        if let Poll::Ready(Ok(did)) = &did
            && some(did)
        {
            self.moved.set(Instant::now());
        }
        did
    }
}
impl AsyncRead for Watched {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let did = Pin::new(&mut self.stream).poll_read(cx, buf);
        self.moved(did, |()| buf.filled().len() > before)
    }
}
impl AsyncWrite for Watched {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let did = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.moved(did, |n| *n > 0)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

type Reading = JoinHandle<io::Result<(Body, Vec<u8>)>>;
/// 送る本文
enum Sending {
    Whole(Option<Bytes>),
    /// ファイルの1つの部分。別のスレッドで、少しずつ読む
    Part {
        reading: Option<Reading>,
        left: u64,
        /// もう接続に渡した量
        read: Rc<Cell<u64>>,
        /// いま渡した分。次を頼まれたら、送れたことにする
        given: u64,
    },
}
impl Sending {
    fn part(body: Body) -> Sending {
        let left = body.size();
        Sending::Part { reading: (left > 0).then(|| read_on(body, left)), left, read: Rc::default(), given: 0 }
    }
    fn read(&self) -> Rc<Cell<u64>> {
        match self {
            Sending::Whole(_) => Rc::default(),
            Sending::Part { read, .. } => read.clone(),
        }
    }
}
fn read_on(mut body: Body, left: u64) -> Reading {
    spawn_blocking(move || {
        let mut buf = vec![0; CHUNK.min(usize::try_from(left).unwrap_or(CHUNK))];
        io::Read::read_exact(&mut body, &mut buf)?;
        Ok((body, buf))
    })
}
impl HttpBody for Sending {
    type Data = Bytes;
    type Error = io::Error;
    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        match self.get_mut() {
            Sending::Whole(body) => Poll::Ready(body.take().map(|b| Ok(Frame::data(b)))),
            Sending::Part { reading, left, read, given } => {
                read.set(*given);
                let Some(now) = reading else { return Poll::Ready(None) };
                let got = ready!(Pin::new(now).poll(cx)).map_err(io::Error::other).flatten();
                *reading = None;
                let (body, buf) = match got {
                    Ok(got) => got,
                    Err(e) => return Poll::Ready(Some(Err(e))),
                };
                *left -= buf.len() as u64;
                *given += buf.len() as u64;
                if *left > 0 {
                    *reading = Some(read_on(body, *left));
                }
                Poll::Ready(Some(Ok(Frame::data(buf.into()))))
            }
        }
    }
    fn is_end_stream(&self) -> bool {
        match self {
            Sending::Whole(body) => body.is_none(),
            Sending::Part { left, .. } => *left == 0,
        }
    }
    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(match self {
            Sending::Whole(body) => body.as_ref().map_or(0, |b| b.len() as u64),
            Sending::Part { left, .. } => *left,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::thread::{self, sleep as pause};

    const MS: Duration = Duration::from_millis(1);

    /// 1回だけ相手をするサーバーにつなぎ、最大500ミリ秒の沈黙まで待つ端末で、work をする
    fn with<T>(serve: impl FnOnce(TcpStreamStd) + Send + 'static, work: impl AsyncFnOnce(Http) -> T) -> T {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut http = Http::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        http.silent = 500 * MS;
        let serving = thread::spawn(move || serve(listener.accept().unwrap().0));
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let out = runtime.block_on(work(http));
        serving.join().unwrap();
        out
    }
    type TcpStreamStd = std::net::TcpStream;
    /// 頭の終わりまで読み、頭を返す
    fn head(s: &mut TcpStreamStd) -> String {
        let mut got = Vec::new();
        while !got.ends_with(b"\r\n\r\n") {
            let mut one = [0];
            s.read_exact(&mut one).unwrap();
            got.push(one[0]);
        }
        String::from_utf8(got).unwrap()
    }
    fn file(size: usize) -> Body {
        let dir = std::env::temp_dir().join(format!("eiscloud-http-{}-{size}", std::process::id()));
        let bodies = crate::bodies::Bodies::new(dir.clone());
        assert!(bodies.create("x").unwrap().unwrap().push(&vec![7; size], None).unwrap());
        let body = bodies.read("x", size as u64).unwrap().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        body
    }

    #[test]
    fn a_slow_reply_is_fine_but_a_silent_one_is_not() {
        let slow = |s: &mut TcpStreamStd, end: &str| {
            head(s);
            let reply = format!("HTTP/1.1 200 OK\r\nx-eiscloud: a\r\ncontent-length: {}\r\n\r\n{}{end}", 12, "[1,2,3,4,5,");
            for c in reply.as_bytes().chunks(8) {
                s.write_all(c).unwrap();
                pause(100 * MS);
            }
        };
        let got = with(move |mut s| slow(&mut s, "]"), async |http| http.call("/v1/me", None, "{}".into()).await);
        let got = got.unwrap();
        assert_eq!((got.status, got.server.as_deref()), (200, Some("a")));
        let silent = move |mut s: TcpStreamStd| {
            slow(&mut s, "");
            pause(1000 * MS);
        };
        assert!(with(silent, async |http| http.call("/v1/me", None, "{}".into()).await).is_err());
    }
    #[test]
    fn a_slow_reader_is_fine_and_progress_is_told() {
        // OS が代わりに受け取っておく量より、ずっと大きくする
        const SIZE: usize = 32 << 20;
        let read = |mut s: TcpStreamStd| {
            let head = head(&mut s).to_lowercase();
            assert!(head.contains(&format!("content-length: {SIZE}\r\n")) && head.contains("authorization: bearer k\r\n"), "{head}");
            let mut buf = vec![0; 256 * 1024];
            for _ in 0..SIZE / buf.len() {
                s.read_exact(&mut buf).unwrap();
                assert!(buf.iter().all(|b| *b == 7));
                pause(10 * MS);
            }
            s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}").unwrap();
        };
        let told = std::cell::RefCell::new(Vec::new());
        let part = PartInfo { group: "g", id: "i", part: 0, hash: "h" };
        let got = with(read, async |http| http.send("k", part, file(SIZE), &|n| told.borrow_mut().push(n)).await);
        assert_eq!(got.unwrap().status, 200);
        let told = told.into_inner();
        assert!(told.len() > 5 && told.is_sorted() && told.last().is_some_and(|n| *n < SIZE as u64), "{told:?}");
    }
    #[test]
    fn a_file_cut_short_is_not_taken_as_whole() {
        let cut = |mut s: TcpStreamStd| {
            assert!(head(&mut s).contains("range: bytes=5-\r\n"));
            s.write_all(b"HTTP/1.1 206 Partial Content\r\ncontent-length: 10\r\n\r\nabc").unwrap();
        };
        with(cut, async |http| {
            let got = http.receive("k", Wanted { group: "g", id: "i", hash: "h" }, 5).await.unwrap();
            let mut body = got.body.unwrap();
            assert_eq!(body.next().await.unwrap().unwrap(), b"abc");
            assert!(body.next().await.is_err());
        });
    }
    /// ほかの場所へ行けと言われても、行かない。続きを頼んだのに、はじめから返ってきたら、使わない
    #[test]
    fn odd_replies() {
        for (reply, status) in [("302 Found\r\nlocation: http://192.0.2.1/", 302), ("200 OK", 500), ("404 Not Found", 404)] {
            let serve = move |mut s: TcpStreamStd| {
                head(&mut s);
                s.write_all(format!("HTTP/1.1 {reply}\r\ncontent-length: 2\r\n\r\n{{}}").as_bytes()).unwrap();
            };
            let got = with(serve, async |http| http.receive("k", Wanted { group: "g", id: "i", hash: "h" }, 5).await).unwrap();
            assert_eq!((got.status, got.body.is_none()), (status, true));
        }
    }

    /// 鍵を持って動き出す前に、つなぐ先を断る
    #[test]
    fn only_https_leaves_this_machine() {
        for ok in
            ["https://example.com", "https://a.example.com:8443/", "https://localhost:1", "https://192.0.2.1", "https://[2001:db8::1]:443"]
        {
            assert!(Http::new(ok).is_ok(), "{ok}");
        }
        for ok in ["http://127.0.0.1:8080", "http://127.0.0.1:8080/", "http://127.9.8.7", "http://[::1]:8080"] {
            assert!(Http::new(ok).is_ok(), "{ok}");
        }
        let far = [
            "http://192.0.2.1:8080",
            "http://0.0.0.0:8080",
            "http://[::]:8080",
            "http://[::ffff:127.0.0.1]:8080",
            "http://[2001:db8::1]",
            "http://128.0.0.1",
            "http://localhost:8080",
            "http://127.0.0.1.example.com",
            "http://127.1",
            "http://2130706433",
        ];
        for url in far {
            assert_eq!(Http::new(url).err(), Some(BadUrl::Insecure), "{url}");
        }
        let odd = [
            "",
            "127.0.0.1:8080",
            "https://",
            "https://example.com/path",
            "https://example.com/?q",
            "https://a@example.com",
            "https://example.com:x",
            "https://exa_mple..com",
            "ftp://127.0.0.1",
            "http://192.0.2.1@127.0.0.1",
            "http://127.0.0.1@192.0.2.1",
            "http://127.0.0.1:99999",
            "http://127.0.0.1:x",
            "http://127.0.0.1/path",
            "http://127.0.0.1/?q",
        ];
        for url in odd {
            assert_eq!(Http::new(url).err(), Some(BadUrl::Invalid), "{url}");
        }
    }
}
