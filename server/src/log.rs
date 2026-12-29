//! ログ。1行に1つの JSON。中身、鍵、登録番号、人の名前、ID、エラーの message は書かない

use std::io::Write;

use crate::app::Failures;
use crate::db::{Outside, Real};
use crate::files::Waiting;

/// ミリ秒の時刻を、2030-01-02T03:04:05.678Z の形にする
pub fn iso(ms: i64) -> String {
    let (days, ms) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    // 3月始まりの暦で数える（うるう日が年の最後に来る）
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (h, m, s, ms) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}.{ms:03}Z")
}

/// 書けなくても（出力の先が閉じていても）、サーバーは止めない
fn line(rest: &str) {
    let _ = writeln!(std::io::stdout().lock(), "{rest}");
}
pub fn listening(port: u16) {
    line(&format!(r#"{{"event":"listening","port":{port}}}"#));
}
/// `waiting drop` が消し終わるのを、起動の途中で待っている
pub fn waiting() {
    line(&format!(r#"{{"at":"{}","event":"waiting","for":"drop"}}"#, iso(Real.now())));
}
pub fn request(route: &str, status: u16, ms: u128) {
    line(&format!(r#"{{"at":"{}","event":"request","route":"{route}","status":{status},"ms":{ms}}}"#, iso(Real.now())));
}
/// 置き場がいっぱいで断った。控えから戻したあとに待っているファイルが場所を取っているのかもしれないので、その量も書く
pub fn full(used: i64, limit: i64, waiting: &Waiting) {
    let until = waiting.until.map_or("null".into(), |at| format!("\"{}\"", iso(at)));
    line(&format!(
        r#"{{"at":"{}","event":"full","used":{used},"limit":{limit},"waitingFiles":{},"waitingBytes":{},"waitingUntil":{until}}}"#,
        iso(Real.now()),
        waiting.files,
        waiting.bytes
    ));
}
/// 片づけで消せなかったもの。種類と数だけを、まとめて1行にする
pub fn expire_failed(failed: &Failures) {
    let count: usize = failed.values().sum();
    let kinds: Vec<String> = failed.iter().map(|(kind, n)| format!(r#""{kind}":{n}"#)).collect();
    line(&format!(r#"{{"at":"{}","event":"expire_failed","count":{count},"kinds":{{{}}}}}"#, iso(Real.now()), kinds.join(",")));
}
pub fn error(kind: &str) {
    line(&format!(r#"{{"at":"{}","event":"error","kind":"{kind}"}}"#, iso(Real.now())));
}

#[cfg(test)]
mod tests {
    #[test]
    fn 時刻の書き方() {
        for (ms, text) in [
            (0, "1970-01-01T00:00:00.000Z"),
            (951_782_400_123, "2000-02-29T00:00:00.123Z"),
            (1_893_553_445_678, "2030-01-02T03:04:05.678Z"),
            (4_107_542_399_999, "2100-02-28T23:59:59.999Z"),
        ] {
            assert_eq!(super::iso(ms), text);
        }
    }
}
