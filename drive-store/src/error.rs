//! できなかった理由。文には、名前、道、ID を入れない（ログに出してよいように）

use std::fmt;
use std::io;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// もっと新しい版のアプリが作った記録。記録は変えていない
    Newer,
    /// ほかのアプリが開いている
    InUse,
    /// 壊れているか、決まりに合わない値がある。何も消していない
    Corrupt,
    /// 保存しようとした `Gate` が決まりに合わない。何も書いていない（記録は壊れていない）
    Gate,
    /// この OS では残せない形の道
    Path,
    /// ファイルやフォルダを用意できない
    Io(io::ErrorKind),
    /// SQLite が失敗した。分かれば種類だけを持つ（文は、道を含むことがあるので持たない）
    Db(Option<rusqlite::ErrorCode>),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Newer => f.write_str("手元の記録が、もっと新しい版のアプリで作られている"),
            Error::InUse => f.write_str("手元の記録を、ほかのアプリが開いている"),
            Error::Corrupt => f.write_str("手元の記録が壊れている"),
            Error::Gate => f.write_str("保存しようとした質問の状態が、決まりに合わない"),
            Error::Path => f.write_str("残せない形の道がある"),
            Error::Io(kind) => write!(f, "手元の記録を用意できない（{kind:?}）"),
            Error::Db(code) => write!(f, "手元の記録を読み書きできない（{code:?}）"),
        }
    }
}
impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Error {
        use rusqlite::Error as E;
        use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
        match e {
            E::FromSqlConversionFailure(..) | E::IntegralValueOutOfRange(..) | E::InvalidColumnType(..) | E::Utf8Error(..) => {
                Error::Corrupt
            }
            e => match e.sqlite_error_code() {
                Some(DatabaseCorrupt | NotADatabase) => Error::Corrupt,
                code => Error::Db(code),
            },
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Io(e.kind())
    }
}

impl From<Error> for io::Error {
    fn from(e: Error) -> io::Error {
        io::Error::other(e)
    }
}
