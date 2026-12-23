//! # EmitSender - 后端→前端事件推送
//!
//! 将后端事件通过 mpsc channel 推送到前端。
//! `EmitSenderTrait` 实现由 `with_emit_table!` 宏自动生成。

use std::sync::Arc;

use lianyin_share::structs::emit::*;
use tokio::sync::mpsc::UnboundedSender;

pub type EmitSenderArc = Arc<EmitSender>;

pub struct EmitSender {
    pub emt_tx: UnboundedSender<Emt>,
}

impl EmitSender {
    /// Checked queue handoff for post-commit operations that report partial
    /// success. This acknowledges enqueueing, not installation by a consumer.
    pub(crate) fn try_emit(&self, event: Emt) -> Result<(), tokio::sync::mpsc::error::SendError<Emt>> {
        self.emt_tx.send(event)
    }
}

/// 自动生成 EmitSenderTrait 实现
/// 由 `with_emit_table!` 宏驱动，无需手动维护
macro_rules! gen_emit_sender_impl {
    ( $( [$fn_name:ident, $variant:ident, $msg_ty:ty] ),* $(,)? ) => {
        #[async_trait::async_trait]
        impl EmitSenderTrait for EmitSender {
            $(
                async fn $fn_name(&self, msg: $msg_ty) {
                    let _ = self.try_emit(Emt::$variant(msg));
                }
            )*
        }
    };
}

lianyin_share::with_emit_table!(gen_emit_sender_impl);
