use crate::protocol::Status;

/// できなかった理由。名前は TypeScript 版の `CloudErrorCode` と同じ
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// つながらない
    Offline,
    /// 登録していないか、外された
    Unregistered,
    /// 登録番号が違うか、期限切れ
    BadCode,
    /// 登録番号の間違いが続いている
    TryLater,
    /// この端末には別の人のデータが残っている
    WrongPerson,
    /// 作り直し用の登録番号だが、この端末には前のデータがないか、本人だと確認できない
    NoPerson,
    /// 作り直し用の登録番号だが、同じ ID の人がもうつないでいる
    PersonExists,
    /// 同じ ID を、別の人が引き継いでいるか、引き継ぐことになっている
    PersonTaken,
    /// 見ていた版から変わっていたので、書かなかった。[`WriteError`] に、どの件かがある
    Changed,
    /// 確認した共有の状態と、いまの状態が違う
    Scope,
    TooLarge,
    Server,
    NotFound,
    Forbidden,
    ScopeChanged,
    Unseen,
    NoFile,
    Invalid,
    /// サーバーに、ファイルを置く場所がない
    Full,
    /// 端末に、ファイルを置く場所がない
    DeviceFull,
    /// 同じものを、別の処理がいま動かしている（[`crate::Cloud::give_file`]、[`crate::Cloud::save_file`]）。Rust 版だけにある
    Busy,
    /// ファイルを送るのを取りやめた
    Stopped,
    /// 手元の記録を読み書きできない。TypeScript 版では、ブラウザの例外がそのまま出る
    Local,
    /// 手元の記録が、もっと新しい版のアプリで作られている。何も変えていない
    NewerStore,
}
impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::Offline => "offline",
            Code::Unregistered => "unregistered",
            Code::BadCode => "bad_code",
            Code::TryLater => "try_later",
            Code::WrongPerson => "wrong_person",
            Code::NoPerson => "no_person",
            Code::PersonExists => "person_exists",
            Code::PersonTaken => "person_taken",
            Code::Changed => "changed",
            Code::Scope => "scope",
            Code::TooLarge => "too_large",
            Code::Server => "server",
            Code::NotFound => "not_found",
            Code::Forbidden => "forbidden",
            Code::ScopeChanged => "scope_changed",
            Code::Unseen => "unseen",
            Code::NoFile => "no_file",
            Code::Invalid => "invalid",
            Code::Full => "full",
            Code::DeviceFull => "device_full",
            Code::Busy => "busy",
            Code::Stopped => "stopped",
            Code::Local => "local",
            Code::NewerStore => "newer_store",
        }
    }
}
impl From<Status> for Code {
    fn from(s: Status) -> Code {
        match s {
            // 断られていないのに、理由を聞かれた
            Status::Ok => Code::Server,
            Status::NotFound => Code::NotFound,
            Status::Forbidden => Code::Forbidden,
            Status::ScopeChanged => Code::ScopeChanged,
            Status::Unseen => Code::Unseen,
            Status::NoFile => Code::NoFile,
            Status::Invalid => Code::Invalid,
        }
    }
}

/// 中身の切れ端がログに出ないように、理由だけを持つ
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error(pub Code);
pub type Result<T> = std::result::Result<T, Error>;

/// 書けなかった。頼んだものは、1つも書いていない
pub struct WriteError {
    pub code: Code,
    /// `Changed` のとき、変わっていた件の全部
    pub changed: Vec<Changed>,
}
/// 見ていた版から変わっていた件
#[derive(Clone, PartialEq, Eq)]
pub struct Changed {
    pub group: String,
    pub id: String,
}
impl From<Error> for WriteError {
    fn from(e: Error) -> WriteError {
        WriteError { code: e.0, changed: Vec::new() }
    }
}
impl From<Code> for WriteError {
    fn from(code: Code) -> WriteError {
        Error(code).into()
    }
}
impl From<rusqlite::Error> for WriteError {
    fn from(e: rusqlite::Error) -> WriteError {
        Error::from(e).into()
    }
}
impl From<WriteError> for Error {
    fn from(e: WriteError) -> Error {
        Error(e.code)
    }
}
/// 渡したファイルを、足せなかったか、送り直せなかった
pub struct PlaceError {
    pub code: Code,
    /// 元の場所に戻せなかったとき、渡したファイルがいまある場所。取り出さずに [`crate::Cloud::forget`] を呼ぶと消える。
    /// 元の場所にあるか、全部消したあとなら、ない
    pub left: Option<std::path::PathBuf>,
}
impl From<Error> for PlaceError {
    fn from(e: Error) -> PlaceError {
        PlaceError { code: e.0, left: None }
    }
}
impl From<Code> for PlaceError {
    fn from(code: Code) -> PlaceError {
        Error(code).into()
    }
}
impl From<PlaceError> for Error {
    fn from(e: PlaceError) -> Error {
        Error(e.code)
    }
}
// 道がログに出ないように、理由だけを見せる
impl std::fmt::Debug for PlaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.code.fmt(f)
    }
}
impl std::fmt::Display for PlaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code.as_str())
    }
}
impl std::error::Error for PlaceError {}

// ID がログに出ないように、理由だけを見せる
impl std::fmt::Debug for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.code.fmt(f)
    }
}
impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code.as_str())
    }
}
impl std::error::Error for WriteError {}

impl From<Code> for Error {
    fn from(code: Code) -> Error {
        Error(code)
    }
}
impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Error {
        Error(Code::Local)
    }
}
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Error {
        Error(Code::Local)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.as_str())
    }
}
impl std::error::Error for Error {}
