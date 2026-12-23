//! Bounded DAV reads return to the existing serial admission/review owner.
use super::*;
use crate::{
    db::ExternalResource,
    external_source::{ExternalVersion, webdav::DavDirectory},
};
use lianyin_media::metadata::ExternalMusicMetadata;
use std::collections::VecDeque;
use tokio::task::JoinSet;

// This operation starts at most two file reads in the existing four-permit
// catalog gate, leaving capacity for directory requests. A branch has at most one file read in flight.
const DIRECTORY_READS: usize = 2;
const FILE_READS: usize = 2;
const PENDING_BRANCHES: usize = 4;

type StagedCover = Option<Box<[u8]>>;

enum FileWork {
    Observe(ExternalEntry, ExternalResource),
    Discover(ExternalEntry),
    Extract(ExternalEntry, ExternalResource, Option<ExternalVersion>),
    VerifyMove(ExternalEntry, Vec<(u8, ExternalResource)>, StagedCover),
}

enum FileResult {
    Observed(ExternalEntry, ExternalResource, Result<ExternalVersion>),
    Discovered(ExternalEntry, Result<(ExternalMusicMetadata, ExternalVersion)>),
    Extracted(
        ExternalEntry,
        ExternalResource,
        Result<(ExternalMusicMetadata, ExternalVersion)>,
    ),
    MoveChecked(
        ExternalEntry,
        Vec<(u8, ExternalResource)>,
        Result<Vec<ExternalResource>>,
        StagedCover,
    ),
}

type PendingFiles = VecDeque<(String, VecDeque<FileWork>)>;

fn queue_file(pending: &mut PendingFiles, branch: &str, work: FileWork, next: bool) {
    if let Some((_, queue)) = pending.iter_mut().find(|(href, _)| href == branch) {
        if next {
            queue.push_front(work);
        } else {
            queue.push_back(work);
        }
    } else {
        pending.push_back((branch.to_owned(), VecDeque::from([work])));
    }
}

impl Handler {
    async fn webdav_file(
        &self,
        op: &CatalogOperation,
        slots: &crate::favorite_sync::runtime::WebDavScanSlots,
        root: &str,
        revision: u64,
        branch: String,
        work: FileWork,
        cancelled: &CancellationToken,
        #[cfg(test)] observer: Option<Arc<super::super::tests::ExtractionObserver>>,
    ) -> Option<(String, FileResult)> {
        let _permit = tokio::select! {
            biased;
            _ = cancelled.cancelled() => return None,
            permit = slots.files.acquire() => permit.ok()?,
        };
        let _source = tokio::select! {
            biased;
            _ = cancelled.cancelled() => return None,
            permit = slots.source.acquire() => permit.ok()?,
        };
        let result = match work {
            FileWork::Observe(mut entry, resource) => {
                let result = async {
                    let config = self.db.external_source_config(root)?.context("external library unavailable")?;
                    tokio::select! {
                        biased;
                        _ = cancelled.cancelled() => anyhow::bail!("external update cancelled"),
                        result = self.catalog_request(op, ExternalReadTarget::observe(&config.connection, &entry.native_id)) => result,
                    }
                }
                .await;
                // Preserve the exact observation for admission and the reader.
                if let Ok(version) = &result {
                    entry.version = version.clone();
                }
                FileResult::Observed(entry, resource, result)
            }
            FileWork::Discover(entry) => {
                let result = self
                    .extract_external_discovery(
                        op,
                        root,
                        revision,
                        &entry,
                        cancelled,
                        #[cfg(test)]
                        observer,
                    )
                    .await;
                FileResult::Discovered(entry, result)
            }
            FileWork::Extract(entry, resource, observed) => {
                let result = self
                    .extract_external_metadata(
                        op,
                        resource.clone(),
                        entry.music.meta.file_name.clone(),
                        observed,
                        cancelled,
                        #[cfg(test)]
                        observer,
                    )
                    .await;
                FileResult::Extracted(entry, resource, result)
            }
            FileWork::VerifyMove(entry, candidates, cover) => {
                let result = tokio::select! {
                    biased;
                    _ = cancelled.cancelled() => return None,
                    result = self.observe_external_move_sources(op, root, &candidates) => result,
                };
                FileResult::MoveChecked(entry, candidates, result, cover)
            }
        };
        Some((branch, result))
    }

    fn admit_webdav_entries(
        &self,
        op: &CatalogOperation,
        root: &str,
        revision: u64,
        entries: &[ExternalEntry],
    ) -> Result<Vec<ExternalResource>> {
        let admitted = op.commit_prepared(|| {
            let admitted = self.db.admit_external_entries(root, revision, entries)?;
            op.record_library_changes(admitted.changed_libraries.iter().cloned())?;
            Ok(admitted)
        })?;
        for library in admitted.changed_libraries {
            self.publish_catalog_scope(op, Some(library));
        }
        Ok(admitted.resources)
    }

    fn queue_webdav_entries(
        &self,
        op: &CatalogOperation,
        root: &str,
        revision: u64,
        branch: &str,
        entries: Vec<ExternalEntry>,
        moves: &mut ExternalMoveIndex,
        pending: &mut PendingFiles,
    ) -> Result<()> {
        let mut names = Vec::new();
        for entry in entries {
            if let Some(id) = self.db.external_instance_for_native(root, &entry.native_id)? {
                if let Some(resource) = self.db.external_resource_for_refresh(id)?.filter(|resource| {
                    resource.version.etag.is_some()
                        || resource.version.last_modified.is_some()
                        || resource.version.size.is_some()
                }) {
                    queue_file(pending, branch, FileWork::Observe(entry, resource), false);
                    continue;
                }
                moves.observed(id);
            } else if !moves.is_empty() {
                // An unoccupied destination is required for source-local moves.
                // Discovery reads are independent; only this owner restores it.
                queue_file(pending, branch, FileWork::Discover(entry), false);
                continue;
            }
            names.push(entry);
        }
        // Fresh names become queryable before any slow tag extraction finishes.
        for chunk in names.chunks(200) {
            let resources = self.admit_webdav_entries(op, root, revision, chunk)?;
            for (entry, resource) in chunk.iter().cloned().zip(resources) {
                queue_file(pending, branch, FileWork::Extract(entry, resource, None), false);
            }
        }
        Ok(())
    }

    fn webdav_file_failed(
        &self,
        op: &CatalogOperation,
        stage: &'static str,
        href: &str,
        error: &anyhow::Error,
    ) -> Result<()> {
        op.report_work_failure(stage, Some(href), error);
        op.record_failure(
            CatalogFailedWork::ExternalPath {
                href: href.to_owned(),
                file: true,
            },
            1,
        )
    }

    async fn commit_webdav_file(
        &self,
        op: &Arc<CatalogOperation>,
        root: &str,
        revision: u64,
        branch: &str,
        result: FileResult,
        moves: &mut ExternalMoveIndex,
        pending: &mut PendingFiles,
    ) -> Result<()> {
        ensure!(!op.cancelled.is_cancelled(), "external update cancelled");
        match result {
            FileResult::Observed(entry, previous, result) => match result {
                Ok(version) => {
                    moves.observed(previous.instance_id);
                    let resources = self.admit_webdav_entries(op, root, revision, std::slice::from_ref(&entry))?;
                    for resource in resources {
                        queue_file(
                            pending,
                            branch,
                            FileWork::Extract(entry.clone(), resource, Some(version.clone())),
                            true,
                        );
                    }
                }
                Err(error) => {
                    if matches!(
                        error.downcast_ref::<ExternalSourceError>(),
                        Some(ExternalSourceError::Missing)
                    ) {
                        op.commit_prepared(|| {
                            op.record_library_changes(self.db.mark_external_missing(
                                previous.instance_id,
                                previous.revision,
                                &previous.version,
                            )?)
                        })?;
                    }
                    self.webdav_file_failed(op, "observe_version", &entry.native_id, &error)?;
                }
            },
            FileResult::Discovered(mut entry, result) => match result {
                Ok((extracted, version)) => {
                    entry.music = extracted.music;
                    entry.version = version;
                    let candidates = moves.candidates(&entry);
                    if candidates.is_empty() {
                        self.commit_webdav_discovery(op, root, revision, &entry, None, extracted.embedded_cover)
                            .await?;
                    } else {
                        queue_file(
                            pending,
                            branch,
                            FileWork::VerifyMove(entry, candidates, extracted.embedded_cover),
                            true,
                        );
                    }
                }
                Err(error) => self.webdav_file_failed(op, "move_discovery", &entry.native_id, &error)?,
            },
            FileResult::MoveChecked(entry, candidates, result, cover) => {
                match result.and_then(|missing| self.commit_external_move(op, root, revision, moves, &entry, missing)) {
                    Ok(moved) => {
                        self.commit_webdav_discovery(op, root, revision, &entry, moved, cover)
                            .await?
                    }
                    Err(error) => {
                        moves.preserve_unconfirmed(&candidates);
                        self.webdav_file_failed(op, "move_discovery", &entry.native_id, &error)?;
                    }
                }
            }
            FileResult::Extracted(entry, mut resource, result) => match result {
                Ok((extracted, version)) => {
                    resource.version = version;
                    let mut metadata = CatalogMetadata::from(&extracted.music);
                    metadata.meta.id = resource.music_id.clone();
                    let descriptions = [(resource, metadata)];
                    self.commit_external_metadata(op, root, revision, &descriptions, true, HashSet::new())
                        .await?;
                    if let Some(cover) = extracted.embedded_cover {
                        self.queue_scanned_cover(op, &descriptions[0].0, cover);
                    }
                }
                Err(error) => self.webdav_file_failed(op, "metadata", &entry.native_id, &error)?,
            },
        }
        Ok(())
    }

    async fn commit_webdav_discovery(
        &self,
        op: &Arc<CatalogOperation>,
        root: &str,
        revision: u64,
        entry: &ExternalEntry,
        moved: Option<lianyin_share::structs::music::MusicId>,
        cover: StagedCover,
    ) -> Result<()> {
        let resources = self.admit_webdav_entries(op, root, revision, std::slice::from_ref(entry))?;
        let descriptions = resources
            .into_iter()
            .map(|resource| {
                let mut metadata = CatalogMetadata::from(&entry.music);
                metadata.meta.id = resource.music_id.clone();
                (resource, metadata)
            })
            .collect::<Vec<_>>();
        self.commit_external_metadata(op, root, revision, &descriptions, true, moved.into_iter().collect())
            .await?;
        if let (Some(cover), Some((resource, _))) = (cover, descriptions.first()) {
            self.queue_scanned_cover(op, resource, cover);
        }
        Ok(())
    }

    async fn webdav_directory(
        &self,
        op: &CatalogOperation,
        slots: &crate::favorite_sync::runtime::WebDavScanSlots,
        connection: &ExternalSourceConnection,
        work: CatalogFailedWork,
    ) -> (CatalogFailedWork, Result<DavDirectory>) {
        let result = async {
            let _permit = tokio::select! {
                biased;
                _ = op.cancelled.cancelled() => anyhow::bail!("external update cancelled"),
                permit = slots.directories.acquire() => permit.context("WebDAV scan slots closed")?,
            };
            let _source = tokio::select! {
                biased;
                _ = op.cancelled.cancelled() => anyhow::bail!("external update cancelled"),
                permit = slots.source.acquire() => permit.context("WebDAV scan slots closed")?,
            };
            match &work {
                CatalogFailedWork::ExternalPath { href, .. } => {
                    self.catalog_request(op, async {
                        Ok(super::super::webdav::directory(connection, href).await?)
                    })
                    .await
                }
                _ => Err(anyhow::anyhow!("invalid WebDAV retry work")),
            }
        }
        .await;
        (work, result)
    }

    pub(super) async fn run_webdav_catalog(
        &self,
        op: &Arc<CatalogOperation>,
        root: &str,
        revision: u64,
        connection: &ExternalSourceConnection,
        inventory: &mut HashSet<String>,
        moves: &mut ExternalMoveIndex,
        #[cfg(test)] observer: Option<Arc<super::super::tests::ExtractionObserver>>,
    ) -> Result<(bool, bool)> {
        let root_work = CatalogFailedWork::ExternalPath {
            href: super::super::base_url(connection)?.path().to_owned(),
            file: false,
        };
        let mut full_root = true;
        let mut pending_directories = VecDeque::from(match &op.retry {
            Some(retry) if !matches!(retry.work.first(), Some(CatalogFailedWork::WholeTarget)) => {
                full_root = retry.work.iter().any(|work| {
                    matches!((work, &root_work),
                        (CatalogFailedWork::ExternalPath { href, file: false }, CatalogFailedWork::ExternalPath { href: root_href, .. }) if href == root_href)
                });
                if full_root {
                    inventory.clear();
                    vec![root_work]
                } else {
                    // When retrying a parent, it decides which descendants can be
                    // observed next. Do not start a cached child retry before it.
                    let parents: HashSet<_> = retry
                        .work
                        .iter()
                        .filter_map(|work| match work {
                            CatalogFailedWork::ExternalPath { href, file: false } => Some(href.trim_end_matches('/')),
                            _ => None,
                        })
                        .collect();
                    retry
                        .work
                        .iter()
                        .filter(|work| match work {
                            CatalogFailedWork::ExternalPath { href, .. } => !href
                                .trim_end_matches('/')
                                .match_indices('/')
                                .any(|(index, _)| parents.contains(&href[..index])),
                            _ => true,
                        })
                        .cloned()
                        .collect()
                }
            }
            _ => {
                inventory.clear();
                vec![root_work]
            }
        });
        let previous_inventory = std::mem::take(inventory);
        let mut completed_retry_parents = HashSet::new();
        let mut enumerated = true;
        let mut seen = HashSet::new();
        let source = self
            .db
            .external_source_id_for_root(root)?
            .context("external connection unavailable")?;
        let slots = self.favorite_sync_runtime.webdav_scan_slots(&source);
        // Fatal errors cancel reads without changing the operation's failure
        // category. Every blocking owner is drained before the parent settles.
        let cancelled = op.cancelled.child_token();
        // Started reads may settle and release their permits while the serial
        // owner waits for a review. Only the owner can start another batch.
        let mut directories = JoinSet::new();
        let mut files = JoinSet::new();
        let mut pending_files = PendingFiles::new();
        let mut active_branches = HashSet::new();
        let mut progress_pending = false;
        let mut next_progress = tokio::time::Instant::now();
        let result = async {
            loop {
                ensure!(!op.cancelled.is_cancelled(), "external update cancelled");
                while directories.len() < DIRECTORY_READS
                    && pending_files.len() + active_branches.len() + directories.len() < PENDING_BRANCHES
                {
                    let Some(work) = pending_directories.pop_front() else { break };
                    let CatalogFailedWork::ExternalPath { href, .. } = &work else {
                        anyhow::bail!("invalid WebDAV retry work");
                    };
                    if seen.insert(href.clone()) {
                        let (handler, operation, slots, connection) = (self.clone(), op.clone(), slots.clone(), connection.clone());
                        directories.spawn(async move { handler.webdav_directory(&operation, &slots, &connection, work).await });
                    }
                }
                while files.len() < FILE_READS {
                    let Some(index) = pending_files.iter().position(|(branch, _)| !active_branches.contains(branch)) else { break };
                    let (branch, mut queue) = pending_files.remove(index).context("pending WebDAV branch disappeared")?;
                    let work = queue.pop_front().context("empty pending WebDAV branch")?;
                    if !queue.is_empty() {
                        pending_files.push_back((branch.clone(), queue));
                    }
                    active_branches.insert(branch.clone());
                    let (handler, operation, slots, root, cancelled) = (self.clone(), op.clone(), slots.clone(), root.to_owned(), cancelled.clone());
                    #[cfg(test)] let observer = observer.clone();
                    files.spawn(async move {
                        handler.webdav_file(&operation, &slots, &root, revision, branch, work, &cancelled,
                            #[cfg(test)] observer).await
                    });
                }
                if directories.is_empty() && files.is_empty() && pending_directories.is_empty() && pending_files.is_empty() {
                    break;
                }
                tokio::select! {
                    _ = op.cancelled.cancelled() => anyhow::bail!("external update cancelled"),
                    _ = tokio::time::sleep_until(next_progress), if progress_pending => {
                        self.publish_catalog_view(op, op.view()?);
                        progress_pending = false;
                        next_progress = tokio::time::Instant::now() + std::time::Duration::from_millis(250);
                    }
                    Some(joined) = files.join_next(), if !files.is_empty() => {
                        let Some((branch, result)) = joined.context("WebDAV file worker failed")? else { continue; };
                        active_branches.remove(&branch);
                        // This is the sole writer of moves, metadata and Review.
                        // A Review pauses further discovery/admission expansion.
                        self.commit_webdav_file(op, root, revision, &branch, result, moves, &mut pending_files).await?;
                        progress_pending = true;
                    }
                    Some(joined) = directories.join_next(), if !directories.is_empty() => {
                        let (work, result) = joined.context("WebDAV directory worker failed")?;
                        let CatalogFailedWork::ExternalPath { href, file } = &work else {
                            anyhow::bail!("invalid WebDAV retry work");
                        };
                        match result {
                            Ok(page) => {
                                ensure!(!op.cancelled.is_cancelled(), "external update cancelled");
                                if !file {
                                    let changed = op.commit_prepared(|| {
                                        let changed = self.db.observe_external_directory(root, revision, href, &page, &op.cancelled)?;
                                        op.record_library_changes(changed.iter().cloned())?;
                                        Ok(changed)
                                    })?;
                                    for id in changed {
                                        self.publish_catalog_scope(op, Some(id));
                                    }
                                    if !previous_inventory.is_empty() && page.is_directory && !page.partial && page.failed_hrefs.is_empty() {
                                        completed_retry_parents.insert(href.trim_end_matches('/').to_owned());
                                    }
                                }
                                if page.partial || (!file && !page.is_directory)
                                    || (*file && page.files.is_empty() && page.failed_hrefs.is_empty())
                                {
                                    enumerated = false;
                                    op.report_incomplete("webdav_directory", &work, 1);
                                    op.record_failure(work.clone(), 1)?;
                                }
                                if !page.failed_hrefs.is_empty() {
                                    enumerated = false;
                                    op.report_incomplete("webdav_properties", &work, page.failed_hrefs.len());
                                }
                                for failed in page.failed_hrefs {
                                    op.record_failure(CatalogFailedWork::ExternalPath {
                                        file: !failed.ends_with('/'), href: failed,
                                    }, 1)?;
                                }
                                pending_directories.extend(page.directories.into_iter().map(|href| {
                                    CatalogFailedWork::ExternalPath { href, file: false }
                                }));
                                inventory.extend(page.files.iter().map(|entry| entry.native_id.clone()));
                                self.queue_webdav_entries(op, root, revision, href, page.files, moves, &mut pending_files)?;
                            }
                            Err(error) => {
                                enumerated = false;
                                op.report_work_failure("webdav_directory", Some(href), &error);
                                op.record_failure(work, 1)?;
                            }
                        }
                        progress_pending = true;
                    }
                }
            }
            Ok((enumerated, full_root))
        }
        .await;
        cancelled.cancel();
        // Directory requests have no blocking owners and may be dropped.
        directories.shutdown().await;
        while files.join_next().await.is_some() {}
        inventory.extend(previous_inventory.into_iter().filter(|entry| {
            entry
                .rsplit_once('/')
                .is_none_or(|(parent, _)| !completed_retry_parents.contains(parent))
        }));
        result
    }
}
