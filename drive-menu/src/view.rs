//! 様子と質問から、メニューの行、絵、重ねたときの説明を決める。

use eisdrive::gate::{Answer, Health, Question, Topic};
use std::collections::BTreeSet;

/// そろえる部分の、いまの様子
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Synced,
    /// 残りの数
    Sending {
        left: u64,
    },
    /// 変わった所を見直している。そろったと言えるまで
    Checking,
    /// そのままではそろわないものがある
    Unsent {
        left: u64,
    },
    Stopped(Reason),
    /// 本人が止めた
    Paused,
}

/// 止まっている理由
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reason {
    Offline,
    Unregistered,
    ServerFull,
    DiskFull,
    FolderMissing,
    FolderReplaced,
    FolderEmpty,
    OtherTerminal,
    /// はじめの同期が終わっていない
    Waiting,
    /// 使い始める手続きが済んでいない
    NotStarted,
    /// 手元の記録を読み書きできない
    Records,
    /// 前の続きが終わっていない
    Recovery,
    /// そのほかの、続けられないエラー
    Error,
    /// 通信のスレッドが止まったので、作り直すのを待っている
    Restarting,
}

impl Reason {
    /// 止める様子でなければ None
    pub fn of_health(health: Health) -> Option<Reason> {
        match health {
            Health::Good | Health::Rewound => None,
            Health::Missing => Some(Reason::FolderMissing),
            Health::Replaced => Some(Reason::FolderReplaced),
            Health::Empty => Some(Reason::FolderEmpty),
        }
    }
    pub(crate) fn text(self) -> &'static str {
        match self {
            Reason::Offline => "つながりません",
            Reason::Unregistered => "このパソコンの登録が外れています",
            Reason::ServerFull => "サーバーの置き場がいっぱいです",
            Reason::DiskFull => "このパソコンの置き場がいっぱいです",
            Reason::FolderMissing => "フォルダが見つかりません",
            Reason::FolderReplaced => "フォルダが別のものに替わりました",
            Reason::FolderEmpty => "フォルダが空になりました",
            Reason::OtherTerminal => "ほかのパソコンが使っているフォルダです",
            Reason::Waiting => "はじめの同期を待っています",
            Reason::NotStarted => "使い始める手続きが済んでいません",
            Reason::Records => "このパソコンの記録を読み書きできません",
            Reason::Recovery => "前の続きを終えられません",
            Reason::Error => "エラーで続けられません",
            Reason::Restarting => "通信をやり直すのを待っています",
        }
    }
}

/// 絵は色ではなく形で分ける
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Picture {
    Synced,
    Sending,
    Stopped,
    /// 答えを待っている
    Asking,
    /// 本人が止めた
    Paused,
}

/// 押したときの動き
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// 質問の番号を付ける。出し直して番号が替わったあとに押されても、新しい質問の答えにはならない
    Answer(u64, Answer),
    OpenFolder,
    /// 設定画面を開く
    Settings,
    /// 「ログイン時に開く」を切り替える
    ToggleLogin,
    Pause,
    Resume,
    Quit,
}

impl Action {
    /// メニューの項目に付ける ID
    pub fn id(self) -> String {
        match self {
            Action::Answer(no, Answer::Allow) => format!("allow:{no}"),
            Action::Answer(no, Answer::Restore) => format!("restore:{no}"),
            Action::OpenFolder => "open".into(),
            Action::Settings => "settings".into(),
            Action::ToggleLogin => "login".into(),
            Action::Pause => "pause".into(),
            Action::Resume => "resume".into(),
            Action::Quit => "quit".into(),
        }
    }
    pub fn parse(id: &str) -> Option<Action> {
        match id.split_once(':') {
            Some(("allow", no)) => no.parse().ok().map(|no| Action::Answer(no, Answer::Allow)),
            Some(("restore", no)) => no.parse().ok().map(|no| Action::Answer(no, Answer::Restore)),
            None if id == "open" => Some(Action::OpenFolder),
            None if id == "settings" => Some(Action::Settings),
            None if id == "login" => Some(Action::ToggleLogin),
            None if id == "pause" => Some(Action::Pause),
            None if id == "resume" => Some(Action::Resume),
            None if id == "quit" => Some(Action::Quit),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Row {
    /// `children` があれば、中の行を持つ
    Line {
        text: String,
        enabled: bool,
        action: Option<Action>,
        children: Vec<Row>,
    },
    /// チェックの印が付く項目。押せる
    Check {
        text: String,
        checked: bool,
        action: Action,
    },
    Separator,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct View {
    pub rows: Vec<Row>,
    pub picture: Picture,
    pub tooltip: String,
}

impl View {
    /// 「ログイン時に開く」を、最後の行（終了）の前に足す
    pub fn with_login(mut self, on: bool) -> View {
        let row = Row::Check { text: "ログイン時に開く".into(), checked: on, action: Action::ToggleLogin };
        self.rows.insert(self.rows.len().saturating_sub(1), row);
        self
    }
}

/// メニューを作り直さず、いまの項目のまま直せるか。違ってよいのは、いちばん上の行の文字と、チェックの印だけ。
/// 作り直すと、開いているメニューには届かない
pub fn same_items(old: &[Row], new: &[Row]) -> bool {
    old.len() == new.len()
        && old.iter().zip(new).enumerate().all(|(i, pair)| match pair {
            (Row::Line { enabled, action, children, .. }, Row::Line { enabled: e, action: a, children: c, .. }) if i == 0 => {
                (enabled, action, children) == (e, a, c)
            }
            (Row::Check { text, action, .. }, Row::Check { text: t, action: a, .. }) => (text, action) == (t, a),
            (old, new) => old == new,
        })
}

fn note(text: impl Into<String>) -> Row {
    Row::Line { text: text.into(), enabled: false, action: None, children: Vec::new() }
}

fn button(text: &str, enabled: bool, action: Action) -> Row {
    Row::Line { text: text.into(), enabled, action: Some(action), children: Vec::new() }
}

/// `sent` は、答えを送った質問の番号。`folder` は、そろえるフォルダを開けるか
pub fn view(status: Status, questions: &[Question], sent: &BTreeSet<u64>, folder: bool) -> View {
    // 止めている間は、質問を出さない。再開したあとの見直しで、また出る
    let paused = status == Status::Paused;
    let questions = if paused { &[][..] } else { questions };
    let asking = questions.iter().any(|q| !sent.contains(&q.no));
    // 答えを送った質問が残っている間は、次の見直しが終わっていない。前の様子が Synced でも、そろったとは言わない
    let status = match status {
        Status::Synced if !asking && !questions.is_empty() => Status::Checking,
        other => other,
    };
    let now = match status {
        Status::Stopped(reason) => format!("止まっています：{}", reason.text()),
        Status::Sending { left } => format!("同期中（残り {} 件）", grouped(left)),
        Status::Checking => "同期中".into(),
        Status::Unsent { left } => format!("同期できないファイルがあります（{} 件）", grouped(left)),
        Status::Synced if asking => "答えを待っています".into(),
        Status::Synced => "同期済み".into(),
        Status::Paused => "一時停止中".into(),
    };
    let picture = match status {
        _ if asking => Picture::Asking,
        Status::Synced => Picture::Synced,
        Status::Sending { .. } | Status::Checking => Picture::Sending,
        Status::Unsent { .. } | Status::Stopped(_) => Picture::Stopped,
        Status::Paused => Picture::Paused,
    };
    let tooltip = if asking { "Eisdrive：答えを待っています".into() } else { format!("Eisdrive：{now}") };

    let mut rows = vec![note(now)];
    rows.extend(questions.iter().map(|q| question(q, sent.contains(&q.no))));
    rows.push(Row::Separator);
    rows.push(button("フォルダを開く", folder, Action::OpenFolder));
    rows.push(button("設定…", true, Action::Settings));
    let (text, action) = if paused { ("再開", Action::Resume) } else { ("一時停止", Action::Pause) };
    rows.push(button(text, true, action));
    rows.push(button("Eisdrive を終了", true, Action::Quit));
    View { rows, picture, tooltip }
}

/// 質問は1行。答えは中の行にだけ置き、1回の押し間違いでは答えないようにする
fn question(q: &Question, answered: bool) -> Row {
    // 画面の数は、答えが効く数と同じにする
    let count = grouped(q.ids.len() as u64);
    let (title, done, allow, restore) = match q.topic {
        Topic::DeletedHere => {
            (format!("このパソコンのフォルダから {count} 件なくなりました"), "なくなった", "ほかの端末でも消す", "このパソコンに戻す")
        }
        Topic::DeletedThere => (format!("ほかの端末で {count} 件消されました"), "消された", "このパソコンでもゴミ箱へ移す", "消さずに戻す"),
        Topic::ChangedHere => {
            (format!("このパソコンで {count} 件の中身が一度に変わりました"), "変わった", "変わった中身を送る", "前の中身に戻す")
        }
    };
    if answered {
        return note(format!("{title}（答えを送りました）"));
    }
    let mut children = vec![note(format!("{done} {count} 件のうち、ファイルは {} 件", grouped(q.files as u64)))];
    if q.files > 0 {
        let folder = q.folder.as_deref().map_or_else(|| "（いちばん上）".into(), shorten);
        children.push(note(format!("いちばん多いフォルダ：{folder}")));
        children.push(note(format!("大きさ：{}", size(q.bytes))));
    }
    children.extend(q.examples.iter().take(EXAMPLES).map(|path| note(shorten(path))));
    let more = q.files.saturating_sub(q.examples.len().min(EXAMPLES));
    if more > 0 && !q.examples.is_empty() {
        children.push(note(format!("ほか {} 件", grouped(more as u64))));
    }
    children.push(Row::Separator);
    children.push(button(allow, true, Action::Answer(q.no, Answer::Allow)));
    children.push(button(restore, true, Action::Answer(q.no, Answer::Restore)));
    Row::Line { text: title, enabled: true, action: None, children }
}

const EXAMPLES: usize = 10;
/// 道を出す長さ（文字の数）
const LONGEST: usize = 48;

/// 行の形を崩す文字。改行などの制御文字と、並びを逆にする文字
pub(crate) fn odd(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// 長ければ途中を省く。ファイル名の終わりが読めるように、後ろを多く残す。改行や、並びを逆にする文字は出さない
fn shorten(path: &str) -> String {
    let chars: Vec<char> = path.chars().map(|c| if odd(c) { '\u{fffd}' } else { c }).collect();
    if chars.len() <= LONGEST {
        return chars.into_iter().collect();
    }
    let head = LONGEST / 3;
    let tail = LONGEST - head - 1;
    chars[..head].iter().chain(&['…']).chain(&chars[chars.len() - tail..]).collect()
}

/// 3桁ごとに区切る
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Finder と同じく、1000 で区切る
pub(crate) fn size(bytes: u64) -> String {
    if bytes < 1000 {
        return format!("{bytes} バイト");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    // 丸めると 1000.0 になる値は、次の単位にする
    while value >= 999.95 && unit < 3 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", ["KB", "MB", "GB", "TB"][unit])
}
