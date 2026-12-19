use std::{fs, path::Path, sync::mpsc::SyncSender};

use explorer_common::{ExplorerError, ExplorerErrorKind};
use explorer_model::{
    ExplorerEvent, FileEntry, FileEntryMetadata, LocationDescriptor, RequestContext, SearchBackend,
    SearchEnginePreference, SearchSourcePhase, SearchTerminal, ShellItemId,
};
use explorer_search::{
    ContentMatch, ContentQuery, Expr, FallbackConfig, SearchOutcome, SearchRequest,
};

use super::{
    RequiredTerminalPublisher, publish_status, search_error, search_filesystem,
    visit_everything_candidates, visit_mft_candidates,
};

pub(super) fn local_scope_error() -> ExplorerError {
    search_error(
        ExplorerErrorKind::Input,
        "檔案內容搜尋僅支援本機資料夾。",
        "content search requires a local filesystem folder",
    )
}

pub(super) fn execute<P: RequiredTerminalPublisher>(
    context: &RequestContext,
    root: &Path,
    engine: SearchEnginePreference,
    query: &ContentQuery,
    events: &SyncSender<ExplorerEvent>,
    terminals: &P,
) -> Result<(), ExplorerError> {
    let scope = fs::canonicalize(root).map_err(|error| {
        search_error(
            ExplorerErrorKind::Availability,
            "無法開啟內容搜尋資料夾。",
            error.to_string(),
        )
    })?;
    if super::local_volume_root(&scope).is_none() {
        return Err(local_scope_error());
    }
    let backend = engine.as_backend();
    publish_status(events, context, backend, SearchSourcePhase::Active, None)?;
    let mut scan = ContentScan {
        context,
        query,
        scope: &scope,
        backend,
        events,
        batch: Vec::with_capacity(32),
        published: false,
        skipped: 0,
    };
    let candidates = scan_candidates(engine, root, context, |candidate| scan.consider(candidate));
    let cancelled = context.cancellation.is_cancelled();
    let terminal = if cancelled {
        SearchTerminal::Cancelled
    } else {
        scan.flush().map_err(|detail| {
            search_error(
                ExplorerErrorKind::Availability,
                "搜尋結果接收端已關閉。",
                detail,
            )
        })?;
        match candidates {
            Err(detail) if !scan.published => SearchTerminal::Failed(search_error(
                ExplorerErrorKind::Availability,
                "檔案內容搜尋無法完成。",
                detail,
            )),
            Err(detail) | Ok(Some(detail)) => SearchTerminal::Partial(search_error(
                ExplorerErrorKind::Availability,
                "檔案內容搜尋只完成部分位置。",
                detail,
            )),
            Ok(None) if scan.skipped != 0 => SearchTerminal::Partial(search_error(
                ExplorerErrorKind::Availability,
                "部分檔案無法讀取或超過內容搜尋的大小上限。",
                format!("skipped_content_files={}", scan.skipped),
            )),
            Ok(None) => SearchTerminal::Finished,
        }
    };
    let phase = match &terminal {
        SearchTerminal::Finished => SearchSourcePhase::Complete,
        SearchTerminal::Cancelled => SearchSourcePhase::Cancelled,
        SearchTerminal::Partial(_) => SearchSourcePhase::Partial,
        SearchTerminal::Failed(_) => SearchSourcePhase::Failed,
    };
    publish_status(events, context, backend, phase, None)?;
    terminals.publish_terminal(ExplorerEvent::SearchFinished {
        context: context.clone(),
        outcome: terminal,
    });
    Ok(())
}

fn scan_candidates(
    engine: SearchEnginePreference,
    root: &Path,
    context: &RequestContext,
    mut file: impl FnMut(&Path) -> Result<(), String>,
) -> Result<Option<String>, String> {
    let all_names = Expr::Text {
        value: "*".to_owned(),
        phrase: false,
        glob: true,
    };
    match engine {
        SearchEnginePreference::Mft => {
            visit_mft_candidates(context, root, |entry| {
                if !entry.is_directory {
                    file(&root.join(entry.relative_path))?;
                }
                Ok(())
            })?;
            Ok(None)
        }
        SearchEnginePreference::Everything => {
            let provider = crate::everything::EverythingProvider::open_adjacent()?;
            visit_everything_candidates(provider, root, &all_names, context, true, |entries| {
                for entry in entries {
                    if !entry.is_container
                        && let Some(path) = entry.location.path()
                    {
                        file(path)?;
                    }
                }
                Ok(())
            })?;
            Ok(None)
        }
        SearchEnginePreference::FileEnumeration => {
            let request = SearchRequest {
                root: root.to_path_buf(),
                expression: all_names,
                cancellation: context.cancellation.clone(),
            };
            // This identity is only used while enumerating. Final matches get a
            // filesystem identity after the contents have been checked.
            let outcome = search_filesystem(
                &request,
                FallbackConfig::default(),
                |path, _| {
                    ShellItemId::from_provider_bytes(
                        crate::navigation::fallback_filesystem_identity(path),
                    )
                },
                |batch| {
                    for hit in batch.hits {
                        if !hit.entry.is_container
                            && let Some(path) = hit.entry.location.path()
                        {
                            file(path).map_err(|_| ())?;
                        }
                    }
                    Ok(())
                },
            );
            match outcome {
                SearchOutcome::Finished(_) | SearchOutcome::Cancelled(_) => Ok(None),
                SearchOutcome::Partial { diagnostic, .. } => Ok(Some(diagnostic.detail)),
                SearchOutcome::Failed(diagnostic) => Err(diagnostic.detail),
            }
        }
    }
}

struct ContentScan<'a> {
    context: &'a RequestContext,
    query: &'a ContentQuery,
    scope: &'a Path,
    backend: SearchBackend,
    events: &'a SyncSender<ExplorerEvent>,
    batch: Vec<FileEntry>,
    published: bool,
    skipped: usize,
}

impl ContentScan<'_> {
    fn consider(&mut self, path: &Path) -> Result<(), String> {
        let cancellation = &self.context.cancellation;
        if cancellation.is_cancelled() {
            return Err("content search cancelled".to_owned());
        }
        let location = LocationDescriptor::FileSystem(path.to_path_buf());
        if crate::thumbnail::requires_cache_only(&location) {
            self.skipped += 1;
            return Ok(());
        }
        let canonical = match fs::canonicalize(path) {
            Ok(path) if path.starts_with(self.scope) => path,
            Ok(_) => return Ok(()),
            Err(_) => {
                self.skipped += 1;
                return Ok(());
            }
        };
        let outcome = if crate::document_search::supports(&canonical) {
            crate::document_search::matches_document(&canonical, self.query, cancellation)
        } else {
            self.query.matches_file(&canonical, cancellation)
        };
        match outcome {
            Ok(ContentMatch::NoMatch) => return Ok(()),
            Ok(ContentMatch::Cancelled) => return Err("content search cancelled".to_owned()),
            Ok(ContentMatch::TooLarge) | Err(_) => {
                self.skipped += 1;
                return Ok(());
            }
            Ok(ContentMatch::Match) => {}
        }
        let Some(id) = item_identity(&canonical) else {
            self.skipped += 1;
            return Ok(());
        };
        self.batch.push(FileEntry {
            id,
            display_name: path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
            location,
            is_container: false,
            metadata: FileEntryMetadata {
                size_bytes: fs::metadata(&canonical).ok().map(|meta| meta.len()),
                ..Default::default()
            },
        });
        if self.batch.len() == 32 {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        if !self.batch.is_empty() {
            self.events
                .send(ExplorerEvent::SearchBatch {
                    context: self.context.clone(),
                    source: self.backend,
                    entries: std::mem::take(&mut self.batch),
                })
                .map_err(|_| "result channel closed".to_owned())?;
            self.published = true;
        }
        Ok(())
    }
}

fn item_identity(path: &Path) -> Option<ShellItemId> {
    crate::navigation::filesystem_identity(path, false)
        .ok()
        .and_then(ShellItemId::from_provider_bytes)
}
