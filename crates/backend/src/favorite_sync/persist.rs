use anyhow::Result;
use lianyin_share::structs::{emit::EmitSenderTrait, emit::FavoritedContentUpdatedMsg, sharing::ContentSource};

use crate::emit_sender::EmitSenderArc;

pub(crate) async fn persist_then_emit_favorited_content_update<P, W>(
    writer: W,
    emit_sender: &EmitSenderArc,
    persist: P,
    build_emit_msg: impl FnOnce(&ContentSource) -> FavoritedContentUpdatedMsg,
) -> Result<ContentSource>
where
    W: FnOnce(P) -> Result<ContentSource>,
{
    let persisted_source = writer(persist)?;
    emit_sender
        .favorited_content_updated(build_emit_msg(&persisted_source))
        .await;
    Ok(persisted_source)
}

#[cfg(test)]
pub(crate) async fn persist_then_emit_favorited_content_update_for_test<P, W>(
    writer: W,
    emit_sender: &EmitSenderArc,
    persist: P,
    build_emit_msg: impl FnOnce(&ContentSource) -> FavoritedContentUpdatedMsg,
) -> Result<ContentSource>
where
    W: FnOnce(P) -> Result<ContentSource>,
{
    persist_then_emit_favorited_content_update(writer, emit_sender, persist, build_emit_msg).await
}
