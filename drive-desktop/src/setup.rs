//! `eisdrive setup`。登録番号を標準入力から読み、[`eisdrive_app::setup`] を呼ぶ。

use std::io::{self, BufRead as _, IsTerminal as _, Read as _};
use std::path::PathBuf;

use eisdrive_app::setup::Error;
use eisdrive_app::{Request, connector};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arguments {
    pub url: String,
    pub name: String,
    pub folder: PathBuf,
    pub data: PathBuf,
    pub family: bool,
}

/// 登録が済んでいれば、番号は使わないので、空でもよい
fn read_code() -> io::Result<String> {
    let input = io::stdin();
    if input.is_terminal() {
        eprintln!("登録番号を入れて Enter（登録が済んでいれば、そのまま Enter）：");
    }
    let mut line = String::new();
    input.lock().take(1000).read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

/// `default` は、データのフォルダが決まった場所か
pub fn setup(arguments: &Arguments, default: bool) -> Result<(), String> {
    let code = read_code().map_err(|_| "登録番号を読めません。1行で入れてください".to_owned())?;
    let request = Request {
        url: &arguments.url,
        code: &code,
        name: &arguments.name,
        folder: &arguments.folder,
        data: &arguments.data,
        create_family: arguments.family,
    };
    eisdrive_app::setup(&request, &connector()).map_err(|e| explain(&e))?;
    let next = if default {
        "Eisdrive.app を開くと、動きます"
    } else {
        "`eisdrive run --data <データのフォルダ>` で動かします"
    };
    println!("使い始める準備ができました。{next}");
    Ok(())
}

/// 何をすればよいかが分かる言葉にする
fn explain(error: &Error) -> String {
    let text = match error {
        Error::Path => "道か URL が使えません。--folder と --data は / から始まる道で、--url は空白なしで指定してください",
        Error::Overlap => "データのフォルダと、そろえるフォルダが重なっています。--data には、--folder の外の場所を指定してください",
        Error::NotFolder => "指定した場所か、その中の「自分だけ」「家族」が、リンクかファイルです。ふつうのフォルダを指定してください",
        Error::Taken => "そのフォルダは、ほかの端末か、ほかのデータのフォルダが使っています。--folder に別の場所を指定してください",
        Error::Busy => {
            "このデータのフォルダを、ほかの Eisdrive が使っています。メニューの「Eisdrive を終了」で終えてから、やり直してください"
        }
        Error::OtherServer => "このデータのフォルダは、別のサーバーで使い始めています。はじめと同じ --url を指定してください",
        Error::OtherPerson => {
            "使い始めた人とは別の人として登録されています。サーバーの管理する人に相談してください。フォルダは変えていません"
        }
        Error::AlreadySetUp => "このデータのフォルダは、別の --folder で使い始めています。はじめと同じ --folder を指定してください",
        Error::Newer => "データのフォルダの設定が、もっと新しい版のものです。新しい Eisdrive を使ってください",
        Error::Broken => "データのフォルダの設定が壊れています。フォルダの中身は残したまま、別の --data と --folder で使い始めてください",
        Error::Records => "手元の記録を読み書きできません。ディスクの空きと、データのフォルダの権限を確認してください",
        Error::Cloud(code) => return cloud(code.as_str()),
        Error::Io(io::ErrorKind::InvalidInput) => "URL が使えません。http:// か https:// から始まるサーバーの URL を指定してください",
        Error::Io(kind) => return format!("読み書きできません（{kind}）。指定した場所の権限と、ディスクの空きを確認してください"),
    };
    text.to_owned()
}

/// 名前は、通信の部品の `Code`
fn cloud(code: &str) -> String {
    let text = match code {
        "offline" => "サーバーにつながりません。--url と、ネットワークと、サーバーが動いていることを確認して、もう一度呼んでください",
        "bad_code" => "登録番号が違うか、期限が切れています。新しい登録番号を出してもらって、もう一度呼んでください",
        "try_later" => "登録番号の間違いが続いています。時間をおいてから、もう一度呼んでください",
        "unregistered" => "この端末の登録がありません。新しい登録番号を出してもらって、もう一度呼んでください",
        "wrong_person" => "この端末には、別の人の登録が残っています。はじめに使った人の登録番号を使ってください",
        "newer_store" => "手元の記録が、もっと新しい版のものです。新しい Eisdrive を使ってください",
        "device_full" => "この端末の置き場がいっぱいです。空けてから、もう一度呼んでください",
        _ => return format!("使い始められません（{code}）。時間をおいて、もう一度呼んでください。続くなら、サーバーを確認してください"),
    };
    text.to_owned()
}
