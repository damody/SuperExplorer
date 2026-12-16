//! `StartSearch` on Linux: file enumeration (`explorer_search::search_filesystem`)
//! and the optional plocate index, which occupies the Everything slot of the
//! shared engine preference. MFT is unavailable on Linux.

use explorer_common::{ExplorerError, ExplorerErrorKind};
use explorer_linux_system::search::{
    LOCATE_UNSUPPORTED_HINT, LocateOutcome, MFT_UNSUPPORTED_HINT, engine_availability,
    plocate_available, search_plocate,
};
use explorer_model::{
    ExplorerEvent, LocationDescriptor, RequestContext, SearchBackend, SearchEnginePreference,
    SearchInput, SearchSourcePhase, SearchSourceStatus, SearchTerminal,
};
use explorer_search::{FallbackConfig, SearchOutcome, SearchRequest, parse, search_filesystem};

use crate::{fs_enum::filesystem_item_id, service::ServiceContext};

const OPERATION: &str = "start search";

fn search_error(
    kind: ExplorerErrorKind,
    message: &str,
    detail: impl Into<String>,
) -> ExplorerError {
    ExplorerError::new(kind, OPERATION, true, message, detail)
}

fn publish_status(
    service: &std::sync::Arc<ServiceContext>,
    context: &RequestContext,
    backend: SearchBackend,
    phase: SearchSourcePhase,
    diagnostic: Option<String>,
) {
    service.publish(ExplorerEvent::SearchStatus {
        context: context.clone(),
        status: SearchSourceStatus {
            backend,
            phase,
            diagnostic,
        },
    });
}

fn finish(
    service: &std::sync::Arc<ServiceContext>,
    context: &RequestContext,
    outcome: SearchTerminal,
) {
    service.publish(ExplorerEvent::SearchFinished {
        context: context.clone(),
        outcome,
    });
}

/// Runs on a request worker; publishes statuses, batches, and exactly one terminal.
pub(crate) fn start_search(
    service: &std::sync::Arc<ServiceContext>,
    context: &RequestContext,
    location: &LocationDescriptor,
    input: &SearchInput,
    engine: SearchEnginePreference,
) -> Result<(), ExplorerError> {
    let expression = parse(input.as_str()).map_err(|error| {
        ExplorerError::new(
            ExplorerErrorKind::Input,
            "parse search query",
            true,
            format!("搜尋條件有誤：{}", error.message),
            error.to_string(),
        )
    })?;
    let locate = plocate_available();
    let availability = engine_availability(location, locate.is_some());
    let engine = availability.resolve(engine);
    let Some(root) = location
        .path()
        .filter(|_| availability.support(engine).is_available())
    else {
        let hint = match engine {
            SearchEnginePreference::Everything => LOCATE_UNSUPPORTED_HINT,
            SearchEnginePreference::Mft => MFT_UNSUPPORTED_HINT,
            SearchEnginePreference::FileEnumeration => engine.unsupported_hint_id(),
        };
        publish_status(
            service,
            context,
            engine.as_backend(),
            SearchSourcePhase::Unavailable,
            Some(hint.to_owned()),
        );
        finish(
            service,
            context,
            SearchTerminal::Failed(search_error(
                ExplorerErrorKind::Availability,
                "目前位置無法使用所選的搜尋引擎。",
                hint,
            )),
        );
        return Ok(());
    };
    if engine == SearchEnginePreference::Everything
        && let Some(binary) = locate
    {
        publish_status(
            service,
            context,
            SearchBackend::LocalIndex,
            SearchSourcePhase::Active,
            None,
        );
        let outcome = search_plocate(
            &binary,
            root,
            &expression,
            &context.cancellation,
            256,
            |path, _| Some(filesystem_item_id(path)),
            |entries| {
                service.publish(ExplorerEvent::SearchBatch {
                    context: context.clone(),
                    source: SearchBackend::LocalIndex,
                    entries,
                });
                Ok(())
            },
        );
        match outcome {
            LocateOutcome::Finished { .. } => {
                publish_status(
                    service,
                    context,
                    SearchBackend::LocalIndex,
                    SearchSourcePhase::Complete,
                    None,
                );
                finish(service, context, SearchTerminal::Finished);
                return Ok(());
            }
            LocateOutcome::Cancelled => {
                publish_status(
                    service,
                    context,
                    SearchBackend::LocalIndex,
                    SearchSourcePhase::Cancelled,
                    None,
                );
                finish(service, context, SearchTerminal::Cancelled);
                return Ok(());
            }
            // The index cannot answer this query: enumerate instead and say so.
            LocateOutcome::NotApplicable(detail) | LocateOutcome::Failed(detail) => {
                publish_status(
                    service,
                    context,
                    SearchBackend::LocalIndex,
                    SearchSourcePhase::Unavailable,
                    Some(detail),
                );
            }
        }
    }
    enumerate(service, context, root, expression);
    Ok(())
}

fn enumerate(
    service: &std::sync::Arc<ServiceContext>,
    context: &RequestContext,
    root: &std::path::Path,
    expression: explorer_search::Expr,
) {
    let backend = SearchBackend::FileSystemFallback;
    publish_status(service, context, backend, SearchSourcePhase::Active, None);
    let request = SearchRequest {
        root: root.to_owned(),
        expression,
        cancellation: context.cancellation.clone(),
    };
    let outcome = search_filesystem(
        &request,
        FallbackConfig::default(),
        |path, _| Some(filesystem_item_id(path)),
        |batch| {
            service.publish(ExplorerEvent::SearchBatch {
                context: context.clone(),
                source: backend,
                entries: batch.hits.into_iter().map(|hit| hit.entry).collect(),
            });
            Ok(())
        },
    );
    let (phase, diagnostic, terminal) = match outcome {
        SearchOutcome::Finished(_) => (SearchSourcePhase::Complete, None, SearchTerminal::Finished),
        SearchOutcome::Cancelled(_) => (
            SearchSourcePhase::Cancelled,
            None,
            SearchTerminal::Cancelled,
        ),
        SearchOutcome::Partial { diagnostic, .. } => (
            SearchSourcePhase::Partial,
            Some(diagnostic.detail.clone()),
            SearchTerminal::Partial(search_error(
                ExplorerErrorKind::Availability,
                "搜尋只完成部分位置。",
                diagnostic.detail,
            )),
        ),
        SearchOutcome::Failed(diagnostic) => (
            SearchSourcePhase::Failed,
            Some(diagnostic.detail.clone()),
            SearchTerminal::Failed(search_error(
                ExplorerErrorKind::Availability,
                "搜尋服務發生錯誤。",
                diagnostic.detail,
            )),
        ),
    };
    publish_status(service, context, backend, phase, diagnostic);
    finish(service, context, terminal);
}
