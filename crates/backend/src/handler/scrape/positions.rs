//! Old rows are read in short batches after activation. Normal observation
//! writes are synchronous with catalog admission and only wake the publisher.
use super::{Arc, EmitSenderTrait, ScrapeScheduler, warn};

pub(super) async fn run(scheduler: Arc<ScrapeScheduler>) {
    let signal = scheduler.db.position_updates();
    let mut backfill = true;
    while !scheduler.shutdown.is_cancelled() {
        if !backfill {
            tokio::select! {
                _=scheduler.shutdown.cancelled()=>break,
                _=signal.notified()=>{}
            }
        }
        let db = scheduler.db.clone();
        let result = tokio::task::spawn_blocking(move || {
            let more = backfill
                && db.backfill_positions(64).unwrap_or_else(|error| {
                    warn!(%error,"发行曲位回填已暂停，保留进度以便下次启动继续");
                    false
                });
            (more, db.take_position_updates())
        })
        .await;
        match result {
            Ok((more, ids)) => {
                backfill = more;
                match ids {
                    Ok(ids) if !ids.is_empty() => scheduler.emit_sender.catalog_positions_changed(ids).await,
                    Ok(_) => {}
                    Err(error) => warn!(%error,"读取曲位变更失败"),
                }
            }
            Err(error) => {
                warn!(%error,"曲位后台任务异常结束");
                break;
            }
        }
    }
}
