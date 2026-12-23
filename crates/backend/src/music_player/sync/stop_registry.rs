//! 全局 spawn_blocking 任务停止信号注册表
//!
//! 问题：ractor actor 的 post_stop 在 Runtime shutdown 时可能被跳过，
//! 导致 spawn_blocking 任务持有的 stop flag 从未被设置，Runtime 析构永久等待。
//!
//! 解决方案：创建 spawn_blocking 任务时注册其 stop flag，后端 shutdown 时
//! 统一设置所有已注册的 flag，确保 Runtime 能正常退出。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

static STOP_FLAGS: Mutex<Vec<Weak<AtomicBool>>> = Mutex::new(Vec::new());

/// 注册一个 stop flag。当后端 shutdown 时，所有已注册的 flag 会被设置为 true。
pub fn register_stop_flag(flag: &Arc<AtomicBool>) {
    let mut flags = STOP_FLAGS.lock().unwrap_or_else(|error| error.into_inner());
    flags.retain(|entry| entry.strong_count() > 0);
    flags.push(Arc::downgrade(flag));
}

/// 设置所有已注册的 stop flag 为 true。
/// 在后端 shutdown 时调用，确保 spawn_blocking 任务能退出。
pub fn stop_all_registered() {
    let mut flags = STOP_FLAGS.lock().unwrap_or_else(|error| error.into_inner());
    for flag in flags.drain(..).filter_map(|entry| entry.upgrade()) {
        flag.store(true, Ordering::Release);
    }
}
