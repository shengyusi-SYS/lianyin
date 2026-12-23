use std::fmt::{Display, Formatter, Result as FmtResult};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use lianyin_share::structs::request::PlaybackSourceScope;

use crate::music_player::file_range::RangeCancel;
use tokio_util::sync::CancellationToken;

/// DirectRead reader cooperative cancellation reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectReadReaderCancelReason {
    #[cfg(test)]
    SupersededByNewSeek,
    Stop,
    Release,
    Drop,
}

/// 段大小（1MB）
pub const SEGMENT_SIZE: usize = 1024 * 1024;

/// 预读触发比例：当前段消费超过此比例时触发下一段预读
pub const PREFETCH_TRIGGER_RATIO: f64 = 0.5;

/// 等待数据就绪的超时时间
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// 段状态
#[derive(Debug)]
pub enum SegmentState {
    /// 空段，无数据
    Empty,
    /// A slot reserved under the manager lock before waking the worker.
    Queued,
    /// 正在加载中（可以读取已到达的部分数据）
    Loading,
    /// 加载完毕，数据完整
    Ready,
    /// 加载出错
    Error(SegmentError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentErrorKind {
    Timeout,
    Other,
}

#[derive(Clone, Debug)]
pub struct SegmentError {
    pub kind: SegmentErrorKind,
    pub message: String,
    pub source_failure: Option<lianyin_share::structs::request::PlaybackSourceFailure>,
}

impl SegmentError {
    pub fn timeout(message: impl Into<String>) -> Self {
        Self {
            kind: SegmentErrorKind::Timeout,
            message: message.into(),
            source_failure: None,
        }
    }

    pub fn other(message: impl Into<String>) -> Self {
        Self {
            kind: SegmentErrorKind::Other,
            message: message.into(),
            source_failure: None,
        }
    }

    pub fn with_source_failure(mut self, failure: lianyin_share::structs::request::PlaybackSourceFailure) -> Self {
        self.source_failure = Some(failure);
        self
    }
}

impl Display for SegmentError {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.write_str(&self.message)
    }
}

/// 单个缓冲段
pub struct Segment {
    /// 该段对应的文件起始偏移
    pub file_offset: u64,
    /// 数据缓冲区（固定 SEGMENT_SIZE）
    pub data: Vec<u8>,
    /// 已填充的有效字节数（Loading 状态下随 chunk 到达递增）
    pub valid: usize,
    /// 段状态
    pub state: SegmentState,
}

impl Segment {
    pub fn new() -> Self {
        Self {
            file_offset: 0,
            data: vec![0u8; SEGMENT_SIZE],
            valid: 0,
            state: SegmentState::Empty,
        }
    }

    pub(super) fn queue(&mut self, file_offset: u64) {
        self.file_offset = file_offset;
        self.valid = 0;
        self.state = SegmentState::Queued;
    }

    pub(super) fn begin_queued_load(&mut self, file_offset: u64) -> bool {
        if !matches!(self.state, SegmentState::Queued) || self.file_offset != file_offset {
            return false;
        }
        self.state = SegmentState::Loading;
        true
    }

    pub(super) fn awaiting(&self, position: u64) -> bool {
        matches!(self.state, SegmentState::Queued | SegmentState::Loading) && self.covers(position)
    }

    pub(super) fn covers(&self, position: u64) -> bool {
        (self.file_offset..self.file_offset.saturating_add(SEGMENT_SIZE as u64)).contains(&position)
    }

    pub(super) fn keep_received_bytes(&mut self) {
        self.state = if self.valid == 0 {
            SegmentState::Empty
        } else {
            SegmentState::Ready
        };
    }

    #[cfg(test)]
    pub(super) fn start_loading(&mut self, file_offset: u64) {
        self.queue(file_offset);
        self.state = SegmentState::Loading;
    }

    /// 检查给定文件位置是否在此段的已有数据范围内
    pub fn contains(&self, position: u64) -> bool {
        matches!(
            self.state,
            SegmentState::Ready | SegmentState::Loading | SegmentState::Error(_)
        ) && position >= self.file_offset
            && position < self.file_offset + self.valid as u64
    }
}

/// 共享缓冲区管理器（Mutex 保护）
pub struct SegmentManager {
    /// 双段缓冲区
    pub segments: [Segment; 2],
    pub(super) last_read_segment: Option<usize>,
    /// 当前 seek 代次（每次 seek +1，用于取消旧请求）
    pub generation: u64,
    /// 文件总大小
    pub file_size: u64,
    /// 预读任务是否已退出
    pub task_exited: bool,
    /// Reader cancellation reason, set by actor-visible cancel handles.
    pub cancel_reason: Option<DirectReadReaderCancelReason>,
    pub source_scope: PlaybackSourceScope,
    pub(super) version_pinned: bool,
    pub(super) header: Vec<u8>,
    inflight_range: Option<RangeCancel>,
}

impl SegmentManager {
    pub(super) fn new(file_size: u64, source_scope: PlaybackSourceScope) -> Self {
        Self {
            segments: [Segment::new(), Segment::new()],
            last_read_segment: None,
            generation: 0,
            file_size,
            task_exited: false,
            cancel_reason: None,
            source_scope,
            version_pinned: false,
            header: Vec::new(),
            inflight_range: None,
        }
    }

    // A bounded prefix keeps signature and tag reads available after a seek.
    pub(super) fn retain_header_bytes(&mut self, offset: u64, bytes: &[u8]) {
        const HEADER_LIMIT: usize = 64 * 1024;
        if !self.version_pinned || offset > self.header.len() as u64 {
            return;
        }
        let overlap = self.header.len() - offset as usize;
        let count = bytes
            .len()
            .saturating_sub(overlap)
            .min(HEADER_LIMIT - self.header.len());
        if count > 0 {
            self.header.extend_from_slice(&bytes[overlap..overlap + count]);
        }
    }

    pub(super) fn reusable_segment(&self, protected_position: Option<u64>) -> Option<usize> {
        self.segments
            .iter()
            .position(|segment| matches!(segment.state, SegmentState::Empty))
            .or_else(|| {
                self.segments
                    .iter()
                    .enumerate()
                    .filter(|(_, segment)| {
                        matches!(segment.state, SegmentState::Ready | SegmentState::Error(_))
                            && protected_position.is_none_or(|position| !segment.contains(position))
                    })
                    .min_by_key(|(index, _)| self.last_read_segment == Some(*index))
                    .map(|(index, _)| index)
            })
    }

    pub(super) fn cached_end(&self, position: u64) -> Option<u64> {
        let header_end = self.header.len() as u64;
        self.segments
            .iter()
            .filter(|segment| segment.contains(position))
            .map(|segment| segment.file_offset + segment.valid as u64)
            .chain((position < header_end).then_some(header_end))
            .max()
    }

    pub(super) fn has_byte(&self, position: u64) -> bool {
        self.cached_end(position).is_some()
    }

    pub(super) fn cancel_range(&mut self) {
        if let Some(cancel) = self.inflight_range.take() {
            cancel.cancel();
        }
    }
}

/// 共享状态（Mutex + Condvar）
pub struct SharedState {
    pub manager: Mutex<SegmentManager>,
    pub(super) stats: super::ReaderStatsHandle,
    pub data_ready: Condvar,
    pub cancel_token: CancellationToken,
}

impl SharedState {
    pub fn new(manager: SegmentManager) -> Self {
        Self {
            manager: Mutex::new(manager),
            stats: super::ReaderStatsHandle::default(),
            data_ready: Condvar::new(),
            cancel_token: CancellationToken::new(),
        }
    }

    pub(super) fn set_inflight_range_cancel(&self, generation: u64, cancel: RangeCancel) -> bool {
        let mut manager = self.manager.lock().unwrap_or_else(|e| e.into_inner());
        if manager.generation != generation || manager.cancel_reason.is_some() {
            cancel.cancel();
            return false;
        }
        manager.inflight_range = Some(cancel);
        true
    }

    pub(super) fn clear_inflight_range_cancel(&self) {
        self.manager.lock().unwrap_or_else(|e| e.into_inner()).inflight_range = None;
    }

    pub(super) fn cancel_inflight_range(&self) {
        self.manager.lock().unwrap_or_else(|e| e.into_inner()).cancel_range();
    }
}

/// 预读命令
pub enum PrefetchCommand {
    /// 加载指定偏移的数据到指定段槽位
    Load {
        segment_index: usize,
        file_offset: u64,
        generation: u64,
        queued_at: std::time::Instant,
    },
}
