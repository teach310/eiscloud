//! 「消してよい」の答えを、ほかの端末に伝える件。1台で答えたら、ほかの端末では聞かない。
//!
//! 答えは、質問を省くだけ。消す指示にはならない。形が読めないもの、印の合わないものは、ないのと同じにして、いままでどおり聞く。

use crate::json::{Raw, push_string};
use crate::protocol::MAX_SAFE;

/// 1件に入れる印の数。1件の上限（256KB）の半分ほどになる
pub const MOST: usize = 2000;
/// これだけたった答えの件は、どの端末が片づけてもよい
pub const KEEP: i64 = 90 * 86_400_000;

/// 消した印の番号と、消した版の番号。どちらもサーバーが配るもので、消し直すと変わる。
/// 件の、その時点の版が、そのとき消されたことだけを指す
pub fn mark(ver: &str, was: &str) -> String {
    format!("{ver}.{was}")
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Consent {
    /// 答えた時刻。形が読めなければ None（印もなく、片づけもしない）
    pub at: Option<i64>,
    pub marks: Vec<String>,
}

/// 答えの件でなければ None。1つでも読めない所があれば、全部を使わない
pub fn read(data: &str) -> Option<Consent> {
    let o = Raw::parse(data)?.object()?;
    if o.get("k")?.string()? != "a" {
        return None;
    }
    let good = || {
        if o.get("v")?.number()? != crate::node::FORM {
            return None;
        }
        let at = o.get("at")?.number().filter(|n| n.fract() == 0.0 && n.abs() <= MAX_SAFE as f64)?;
        let marks: Vec<String> = o.get("ok")?.array(MOST)?.iter().map(|m| Some(m.string()?.into_owned())).collect::<Option<_>>()?;
        let whole = |m: &String| m.split_once('.').is_some_and(|(ver, was)| !ver.is_empty() && !was.is_empty() && !was.contains('.'));
        marks.iter().all(whole).then_some(Consent { at: Some(at as i64), marks })
    };
    Some(good().unwrap_or_default())
}

/// 本人の答えからだけ作る（[`crate::plan`]）。ほかから作れないように、外には出さない
pub(crate) fn write(at: i64, marks: &[String]) -> String {
    let mut out = format!("{{\"v\":1,\"k\":\"a\",\"at\":{at},\"ok\":[");
    for (i, m) in marks.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_string(&mut out, m);
    }
    out.push_str("]}");
    out
}
