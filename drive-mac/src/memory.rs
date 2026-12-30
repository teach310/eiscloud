//! 解放したメモリを OS に返す。

#![allow(unsafe_code)]

use std::ffi::c_void;

// SDK の malloc/malloc.h：`size_t malloc_zone_pressure_relief(malloc_zone_t *zone, size_t goal);`
unsafe extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
}

/// アロケータが解放済みで持ったままの分を、できるだけ返す。使っている分には触らない
pub fn release_memory() {
    // SAFETY: 宣言はヘッダーと同じ。`zone` が NULL なら全部のゾーン、`goal` が 0 なら返せるだけ返す、と決まっていて、
    // ポインタは読み書きされない。どのスレッドから呼んでもよい
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}
