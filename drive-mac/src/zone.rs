//! この端末の時刻と、UTC の差。

use objc2::rc::autoreleasepool;
use objc2_foundation::NSTimeZone;

/// いまの差（ミリ秒）。日本なら 9 時間分の正の数
pub fn utc_offset_ms() -> i64 {
    autoreleasepool(|_| (NSTimeZone::localTimeZone().secondsFromGMT() as i64).saturating_mul(1000))
}
