//! Command routing. One arm per command; each arm calls exactly one subsystem handler, so later
//! porting phases only edit their own module (see the table in `lib.rs`).
//!
//! Handlers return `Err` instead of publishing a failure themselves; [`terminal_failure`] turns
//! it into the command's typed terminal event, mirroring `explorer-shell-win`'s contract.

use std::sync::Arc;

use explorer_common::{ErrorSeverity, ExplorerError, ExplorerErrorKind, record_process_error};
use explorer_model::{
    BreadcrumbTerminal, ExplorerCommand, ExplorerEvent, OpenDisposition, OperationTerminal,
    RequestContext,
};

use crate::service::ServiceContext;

pub(crate) fn dispatch(command: &ExplorerCommand, service: &Arc<ServiceContext>) {
    if let ExplorerCommand::Cancel { request_id } = command {
        service.cancel(*request_id);
        return;
    }
    let Some(context) = command.context().cloned() else {
        return;
    };
    service.register(&context);
    if !runs_on_worker(command) {
        run(command, context, service);
        return;
    }
    let worker_service = Arc::clone(service);
    let worker_command = command.clone();
    let worker_context = context.clone();
    let spawned = std::thread::Builder::new()
        .name("shell-linux-request".to_owned())
        .spawn(move || run(&worker_command, worker_context, &worker_service));
    if let Err(error) = spawned {
        let error = ExplorerError::new(
            ExplorerErrorKind::Availability,
            "start request worker",
            true,
            "系統忙碌中，請稍後再試。",
            error.to_string(),
        );
        service.unregister(context.request_id);
        service.publish(terminal_failure(command, context, error));
    }
}

/// Filesystem-bound commands get their own thread so a slow mount never blocks the dispatcher.
/// Subsystems that stay inline must return quickly (start their own workers when they do I/O).
const fn runs_on_worker(command: &ExplorerCommand) -> bool {
    matches!(
        command,
        ExplorerCommand::Navigate { .. }
            | ExplorerCommand::Refresh { .. }
            | ExplorerCommand::ResolveAncestry { .. }
            | ExplorerCommand::EnumerateChildContainers { .. }
            | ExplorerCommand::EnumerateColumn { .. }
            | ExplorerCommand::ResolveColumnCycle { .. }
            | ExplorerCommand::OpenItem { .. }
            | ExplorerCommand::ExecuteFileOperation { .. }
            | ExplorerCommand::DataTransfer { .. }
            | ExplorerCommand::StartSearch { .. }
            | ExplorerCommand::DiscoverLockOwners { .. }
            | ExplorerCommand::CloseLockOwners { .. }
    )
}

fn run(command: &ExplorerCommand, context: RequestContext, service: &Arc<ServiceContext>) {
    tracing::trace!(request_id = ?context.request_id, "shell-linux request started");
    let result = route(command, &context, service);
    service.unregister(context.request_id);
    tracing::trace!(
        request_id = ?context.request_id,
        ok = result.is_ok(),
        "shell-linux request finished"
    );
    if let Err(error) = result {
        if error
            .technical_detail
            .starts_with(crate::errors::UNSUPPORTED_ON_LINUX_OPERATION_PREFIX)
        {
            // Icon/thumbnail requests arrive per row; unported subsystems must not flood the log.
            tracing::debug!(operation = %error.operation, "command not yet supported on Linux");
        } else {
            let severity = if error.kind == ExplorerErrorKind::Cancellation {
                ErrorSeverity::Warning
            } else {
                ErrorSeverity::Error
            };
            record_process_error(severity, "shell-linux", &error.operation, &error, Some(file!()));
        }
        service.publish(terminal_failure(command, context, error));
    }
}

fn route(
    command: &ExplorerCommand,
    context: &RequestContext,
    service: &Arc<ServiceContext>,
) -> Result<(), ExplorerError> {
    match command {
        ExplorerCommand::Navigate { location, .. } | ExplorerCommand::Refresh { location, .. } => {
            crate::fs_enum::navigate(service, context, location)
        }
        ExplorerCommand::ResolveAncestry { location, .. } => {
            crate::namespace::resolve_ancestry(service, context, location)
        }
        ExplorerCommand::EnumerateChildContainers {
            parent,
            segment_id,
            menu_generation,
            ..
        } => crate::namespace::enumerate_child_containers(
            service,
            context,
            parent,
            *segment_id,
            *menu_generation,
        ),
        ExplorerCommand::EnumerateColumn {
            location,
            branch_revision,
            ..
        } => crate::fs_enum::enumerate_column(service, context, location, *branch_revision),
        ExplorerCommand::ResolveColumnCycle {
            location,
            ancestors,
            branch_revision,
            column,
            item,
            ..
        } => crate::fs_enum::resolve_column_cycle(
            service,
            context,
            location,
            ancestors,
            *branch_revision,
            *column,
            item,
        ),
        ExplorerCommand::OpenItem {
            item, disposition, ..
        } => match disposition {
            OpenDisposition::CurrentTab | OpenDisposition::NewTab => {
                crate::fs_enum::navigate(service, context, &item.location)
            }
            OpenDisposition::DefaultApplication => {
                crate::open_with::open_item(service, context, item)
            }
        },
        ExplorerCommand::ExecuteFileOperation { request, .. } => {
            crate::file_ops::execute_file_operation(service, context, request)
        }
        ExplorerCommand::DataTransfer { request, .. } => {
            crate::clipboard::data_transfer(service, context, request)
        }
        ExplorerCommand::ShowContextMenu { request, .. } => {
            crate::context_menu::show_context_menu(service, context, request)
        }
        ExplorerCommand::StartSearch {
            location,
            input,
            engine,
            ..
        } => crate::search::start_search(service, context, location, input, *engine),
        ExplorerCommand::LoadShellIcon { key, .. } => {
            crate::icons::load_shell_icon(service, context, key)
        }
        ExplorerCommand::LoadThumbnail {
            key,
            location,
            cache_only,
            ..
        } => crate::thumbnails::load_thumbnail(service, context, key, location, *cache_only),
        ExplorerCommand::ClearThumbnailCache { .. } => {
            crate::thumbnails::clear_thumbnail_cache(service, context)
        }
        ExplorerCommand::PreviewHost { command, .. } => {
            crate::preview::preview_host(service, context, command)
        }
        ExplorerCommand::DiscoverLockOwners { request, .. } => {
            crate::lock_owners::discover_lock_owners(service, context, request)
        }
        ExplorerCommand::CloseLockOwners { request, .. } => {
            crate::lock_owners::close_lock_owners(service, context, request)
        }
        ExplorerCommand::Cancel { .. } => Ok(()),
    }
}

/// Preserves each command's typed terminal contract when its handler fails. Generic `Failed` is
/// reserved for commands without a typed terminal (same mapping as `explorer-shell-win`).
pub(crate) fn terminal_failure(
    command: &ExplorerCommand,
    context: RequestContext,
    error: ExplorerError,
) -> ExplorerEvent {
    match command {
        ExplorerCommand::ExecuteFileOperation { .. }
        | ExplorerCommand::DataTransfer { .. }
        | ExplorerCommand::OpenItem {
            disposition: OpenDisposition::DefaultApplication,
            ..
        } => ExplorerEvent::OperationFinished {
            context,
            outcome: OperationTerminal::Failed(error),
        },
        ExplorerCommand::ShowContextMenu { .. } => ExplorerEvent::ContextMenuFinished {
            context,
            outcome: explorer_model::ContextMenuOutcome::Failed { error },
        },
        ExplorerCommand::PreviewHost { command, .. } => ExplorerEvent::PreviewHostFinished {
            context,
            outcome: explorer_model::PreviewHostTerminal::Failed {
                generation: command.generation(),
                error: if error.kind == ExplorerErrorKind::Availability {
                    explorer_model::PreviewHostError::Unsupported
                } else {
                    explorer_model::PreviewHostError::Crash
                },
            },
        },
        ExplorerCommand::DiscoverLockOwners { .. } => ExplorerEvent::LockOwnersDiscovered {
            context,
            outcome: explorer_model::LockOwnerDiscoveryTerminal::Failed(error),
        },
        ExplorerCommand::CloseLockOwners { .. } => ExplorerEvent::LockOwnersClosed {
            context,
            outcome: explorer_model::LockOwnerCloseTerminal::Failed(error),
        },
        ExplorerCommand::StartSearch { .. } => ExplorerEvent::SearchFinished {
            context,
            outcome: explorer_model::SearchTerminal::Failed(error),
        },
        ExplorerCommand::ResolveAncestry { .. } => ExplorerEvent::AncestryFinished {
            context,
            outcome: BreadcrumbTerminal::Failed(error),
        },
        ExplorerCommand::EnumerateColumn {
            location,
            branch_revision,
            ..
        } => ExplorerEvent::ColumnDirectoryFinished {
            context,
            branch_revision: *branch_revision,
            location: location.clone(),
            outcome: if error.kind == ExplorerErrorKind::Cancellation {
                explorer_model::ColumnListingTerminal::Cancelled
            } else {
                explorer_model::ColumnListingTerminal::Failed(error)
            },
        },
        ExplorerCommand::ResolveColumnCycle {
            location,
            branch_revision,
            column,
            item,
            ..
        } => ExplorerEvent::ColumnCycleResolved {
            context,
            branch_revision: *branch_revision,
            column: *column,
            item: item.clone(),
            location: location.clone(),
            outcome: explorer_model::ColumnCycleOutcome::Failed(error),
        },
        ExplorerCommand::EnumerateChildContainers {
            segment_id,
            menu_generation,
            ..
        } => ExplorerEvent::ChildContainersFinished {
            context,
            segment_id: *segment_id,
            menu_generation: *menu_generation,
            outcome: BreadcrumbTerminal::Failed(error),
        },
        ExplorerCommand::LoadThumbnail { key, .. } => ExplorerEvent::ThumbnailFinished {
            context,
            key: key.clone(),
            outcome: explorer_model::ThumbnailTerminal::Fallback(
                explorer_model::ThumbnailFallbackReason::Unsupported,
            ),
        },
        ExplorerCommand::LoadShellIcon { key, .. } => ExplorerEvent::ShellIconFailed {
            context,
            key: key.clone(),
            reason: explorer_model::ShellIconFallbackReason::ShellUnavailable,
        },
        ExplorerCommand::ClearThumbnailCache { .. } => ExplorerEvent::ThumbnailCacheCleared {
            context,
            success: false,
        },
        ExplorerCommand::Navigate { .. }
        | ExplorerCommand::Refresh { .. }
        | ExplorerCommand::OpenItem { .. }
        | ExplorerCommand::Cancel { .. } => ExplorerEvent::Failed { context, error },
    }
}
