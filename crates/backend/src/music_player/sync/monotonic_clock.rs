//! 单调微秒时钟：提供与 wall clock 调整无关的单调时间戳。
//!
//! - `monotonic_usec()`: 返回单调微秒时间戳（i64），callback-safe。
//!   首次调用自动初始化（`Once::call_once`），后续调用仅读取缓存。
//! - `init_monotonic_clock()`: 可选预热，在启动阶段提前缓存 OS 资源，
//!   避免首次 `monotonic_usec()` 在 cpal callback 路径中执行分配/阻塞。

use std::sync::Once;

// ── macOS ──

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
unsafe extern "C" {
    fn mach_continuous_time() -> u64;
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
}

// ── Linux / Android ──

#[cfg(any(target_os = "linux", target_os = "android"))]
use libc::{CLOCK_BOOTTIME, CLOCK_MONOTONIC, clock_gettime, timespec};

// ── Windows ──

#[cfg(target_os = "windows")]
unsafe extern "system" {
    fn QueryPerformanceCounter(lpPerformanceCount: *mut i64) -> i32;
    fn QueryPerformanceFrequency(lpFrequency: *mut i64) -> i32;
}

// ── 一次性初始化状态 ──

static INIT: Once = Once::new();

#[cfg(any(target_os = "macos", target_os = "ios"))]
static mut MACH_TIMEBASE: MachTimebaseInfo = MachTimebaseInfo { numer: 0, denom: 0 };

#[cfg(target_os = "windows")]
static mut QPC_FREQ: i64 = 0;

/// 可选预热：缓存 timebase / frequency 等 OS 资源。
///
/// 多次调用安全（幂等），仅首次执行初始化。
/// `monotonic_usec()` 首次调用时会自动初始化，此函数仅用于在启动阶段提前
/// 完成初始化，避免首次时间戳获取在 cpal callback 路径中执行系统调用。
pub fn init_monotonic_clock() {
    INIT.call_once(|| {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        unsafe {
            let mut tb = MachTimebaseInfo { numer: 0, denom: 0 };
            let ret = mach_timebase_info(&mut tb);
            if ret != 0 || tb.denom == 0 {
                // 极端异常：使用默认值（numer=1, denom=1 即 1:1 映射）
                MACH_TIMEBASE = MachTimebaseInfo { numer: 1, denom: 1 };
            } else {
                MACH_TIMEBASE = tb;
            }
        }
        #[cfg(target_os = "windows")]
        unsafe {
            let mut freq: i64 = 0;
            if QueryPerformanceFrequency(&mut freq) == 0 {
                freq = 1; // 极端兜底，避免后续除零
            }
            QPC_FREQ = freq;
        }
        // Linux/Android: clock_gettime(2) 无需缓存
    });
}

/// 返回单调微秒时间戳。
///
/// 首次调用自动初始化（幂等，`Once::call_once`），后续调用仅读取缓存。
/// callback-safe：初始化后的调用不分配、阻塞或等待锁。
///
/// 返回值保证:
/// - 任意两次调用满足后一次 `>=` 前一次
/// - 不受 wall clock 调整影响
/// - OS API 返回的 `u64` 微秒值使用饱和截断转为 `i64`
pub fn monotonic_usec() -> i64 {
    init_monotonic_clock();
    monotonic_usec_impl()
}

/// 将 OS 层返回的 `u64` 微秒值饱和截断为 `i64`。
///
/// 超出 `i64::MAX` 时返回 `i64::MAX`。
/// 公开为 `pub(crate)` 以支持纯函数单元测试。
#[cfg(test)]
pub(crate) fn saturate_u64_usec(val: u64) -> i64 {
    val.min(i64::MAX as u64) as i64
}

/// 将宽中间计算得到的微秒值饱和截断为 `i64`。
///
/// 平台 clock 转换可能先在 `u128` 中完成，必须在变窄到 `u64` 前 clamp，
/// 否则极端值会先发生截断。
pub(crate) fn saturate_u128_usec(val: u128) -> i64 {
    val.min(i64::MAX as u128) as i64
}

// ── 平台实现 ──

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn monotonic_usec_impl() -> i64 {
    let ticks = unsafe { mach_continuous_time() };
    let tb = unsafe { std::ptr::read(&raw const MACH_TIMEBASE) };
    if tb.denom == 0 {
        return 0; // 安全兜底
    }
    let (numer, denom) = (tb.numer, tb.denom);
    // ticks * numer / denom = 纳秒，用 u128 防溢出
    let nanos = (ticks as u128) * (numer as u128) / (denom as u128);
    saturate_u128_usec(nanos / 1_000)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn monotonic_usec_impl() -> i64 {
    let mut ts: timespec = unsafe { std::mem::zeroed() };
    let ret = unsafe { clock_gettime(CLOCK_BOOTTIME, &mut ts) };
    if ret != 0 {
        // CLOCK_BOOTTIME 不可用时回退到 CLOCK_MONOTONIC
        unsafe {
            clock_gettime(CLOCK_MONOTONIC, &mut ts);
        }
    }
    let micros = (ts.tv_sec as u64)
        .saturating_mul(1_000_000)
        .saturating_add((ts.tv_nsec / 1_000) as u64);
    saturate_u128_usec(micros as u128)
}

#[cfg(target_os = "windows")]
fn monotonic_usec_impl() -> i64 {
    let mut counter: i64 = 0;
    unsafe {
        QueryPerformanceCounter(&mut counter);
    }
    let freq = unsafe { QPC_FREQ };
    // counter * 1_000_000 / freq = 微秒，用 u128 防溢出
    if freq > 0 && counter >= 0 {
        saturate_u128_usec((counter as u128) * 1_000_000 / (freq as u128))
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── 测试 1: 连续调用单调 ──
    #[test]
    fn consecutive_calls_are_monotonic() {
        init_monotonic_clock();
        let a = monotonic_usec();
        let b = monotonic_usec();
        assert!(b >= a, "monotonic_usec must be monotonic: a={a}, b={b}");
    }

    // ── 测试 2: 短循环内最终前进 ──
    #[test]
    fn advances_within_short_loop() {
        init_monotonic_clock();
        let start = monotonic_usec();
        let mut advanced = false;
        for _ in 0..1000 {
            let now = monotonic_usec();
            if now > start {
                advanced = true;
                break;
            }
        }
        assert!(advanced, "monotonic_usec must advance within 1000 iterations");
    }

    // ── 测试 3: 10ms sleep 后至少前进 5ms ──
    #[test]
    #[cfg_attr(target_os = "windows", ignore = "sleep granularity too coarse on Windows")]
    fn sleep_10ms_advances_at_least_5ms() {
        init_monotonic_clock();
        let before = monotonic_usec();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let after = monotonic_usec();
        let delta = after - before;
        assert!(
            delta >= 5_000,
            "after 10ms sleep, clock advanced only {delta}us (need >= 5000us)"
        );
    }

    // ── 测试 4: 饱和截断 helper 大数输入不溢出 ──
    #[test]
    fn saturate_u64_max_returns_i64_max() {
        assert_eq!(
            saturate_u64_usec(u64::MAX),
            i64::MAX,
            "u64::MAX should saturate to i64::MAX"
        );
    }

    #[test]
    fn saturate_zero_returns_zero() {
        assert_eq!(saturate_u64_usec(0), 0);
    }

    #[test]
    fn saturate_i64_max_returns_i64_max() {
        assert_eq!(saturate_u64_usec(i64::MAX as u64), i64::MAX);
    }

    #[test]
    fn saturate_i64_max_plus_one_returns_i64_max() {
        assert_eq!(
            saturate_u64_usec(i64::MAX as u64 + 1),
            i64::MAX,
            "values above i64::MAX should saturate"
        );
    }

    #[test]
    fn saturate_u128_above_i64_max_returns_i64_max() {
        assert_eq!(
            saturate_u128_usec(u64::MAX as u128 + 1),
            i64::MAX,
            "wide clock conversions must clamp before narrowing"
        );
    }

    // ── 测试 5: init_monotonic_clock 多次调用不 panic ──
    #[test]
    fn init_monotonic_clock_is_idempotent() {
        // 多次调用不应 panic
        init_monotonic_clock();
        init_monotonic_clock();
        init_monotonic_clock();
    }
}
