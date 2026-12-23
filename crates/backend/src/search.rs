//! 搜索相关公共常量（本地 Invoke / P2P Request 共享）

/// 单次搜索分页的最大返回条数。本地与 P2P 路径统一使用，防止 DoS。
pub const MAX_SEARCH_LIMIT: u32 = 2000;

/// 搜索关键词的最大字符数（按 Unicode 字符计）；前端限长并校验，后端保留截断兜底。
pub use lianyin_share::user_text::SEARCH_MAX_CHARACTERS as MAX_KEYWORD_CHARS;

pub mod fts5_escape;
pub mod normalize;
pub(crate) mod query;
pub mod segment;

pub use fts5_escape::fts5_quote;
pub use normalize::{
    ScriptBucket, TextSortParts, build_exact_match_key, build_script_sort_parts, build_sort_key, normalize_field,
    normalize_query,
};
pub use segment::{Segment, segment_by_script};
