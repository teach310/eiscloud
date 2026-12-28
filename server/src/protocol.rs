//! やりとりの上限と、ID の形。端末の側の `src/shared/protocol.ts` と同じにする

/// 1件の中身（JSON 文字列の UTF-8 バイト数）
pub const DATA_BYTES: usize = 256 * 1024;
/// 中身の入れ子の深さ
pub const DATA_DEPTH: usize = 100;
/// 1回に受け取るリクエスト全体
pub const BODY_BYTES: usize = 2 * 1024 * 1024;
pub const OPS_PER_REQUEST: usize = 200;
/// 1つの共有の切り替えで取り消せる、前の共有の数
pub const CANCELS: usize = 100;
/// 共有に付けられる版の数
pub const SHOWN: usize = 20_000;
/// 1回の返事に入れる行数と量の目安（最低1行は入れる）
pub const PAGE_ROWS: usize = 500;
pub const PAGE_BYTES: i64 = 1024 * 1024;
/// 名前の長さ（JavaScript の `length`）
pub const NAME_CHARS: usize = 64;
/// 前の版と、消したものを残す長さ
pub const KEEP_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// 控えから戻したあとに、記録がないまま残っているファイルを残す長さ。
/// 使う件を持っているのが、長くつないでいない端末だけかもしれないので、長くする
pub const WAIT_MS: i64 = 180 * 24 * 60 * 60 * 1000;
/// ファイルは、この大きさに分けて送る。最後だけ短い
pub const PART_BYTES: i64 = 4 * 1024 * 1024;
/// 1つの版が使えるファイルの数
pub const FILES: usize = 100;
/// 登録のときに言える、前のサーバーの数
pub const SERVERS: usize = 8;
/// 送りかけのファイルを残す長さ
pub const UPLOAD_KEEP_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// JavaScript の `Number.MAX_SAFE_INTEGER`
pub const MAX_SAFE: i64 = (1 << 53) - 1;

fn is_id(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
pub fn is_person_id(s: &str) -> bool {
    is_id(s, 8, 40)
}
/// 人の秘密。32 バイトの乱数を base64url で書いたもの
pub fn is_secret(s: &str) -> bool {
    is_id(s, 43, 43)
}
pub fn is_item_id(s: &str) -> bool {
    is_id(s, 1, 64)
}
/// 端末が乱数で作る。短いと、ほかの人のものを当てられる
pub fn is_file_id(s: &str) -> bool {
    is_id(s, 16, 64)
}
/// SHA-256 を16進で書いたもの
pub fn is_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
pub fn is_group_id(s: &str) -> bool {
    s.split_once('.').is_some_and(|(owner, rest)| is_person_id(owner) && is_id(rest, 16, 64))
}
pub fn is_service(s: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (1..=32).contains(&s.len()) && plain(s.as_bytes()[0]) && s.bytes().all(|b| plain(b) || b == b'-')
}
/// まとまりの ID は「持ち主の ID.乱数」。ID だけで持ち主が決まるので、他人の ID を名乗って作れない
pub fn owner_of(group: &str) -> &str {
    group.split_once('.').map_or("", |(owner, _)| owner)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Private,
    Family,
}
impl Scope {
    pub fn parse(s: &str) -> Option<Scope> {
        match s {
            "private" => Some(Scope::Private),
            "family" => Some(Scope::Family),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Private => "private",
            Scope::Family => "family",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    NotFound,
    Forbidden,
    ScopeChanged,
    Unseen,
    /// 使っているファイルが、ない、見えない、まだ届いていない、のどれか（区別しない）
    NoFile,
    Invalid,
}
impl Status {
    const ALL: [Status; 7] =
        [Status::Ok, Status::NotFound, Status::Forbidden, Status::ScopeChanged, Status::Unseen, Status::NoFile, Status::Invalid];
    pub fn parse(s: &str) -> Option<Status> {
        Status::ALL.into_iter().find(|v| v.as_str() == s)
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::NotFound => "not_found",
            Status::Forbidden => "forbidden",
            Status::ScopeChanged => "scope_changed",
            Status::Unseen => "unseen",
            Status::NoFile => "no_file",
            Status::Invalid => "invalid",
        }
    }
}
