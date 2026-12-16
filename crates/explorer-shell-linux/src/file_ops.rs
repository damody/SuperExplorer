//! Copy / move / rename / mkdir / delete with progress, conflicts and cancellation, backed by
//! `explorer_linux_fileops::file_ops`. Recycle deletes go to the freedesktop Trash.

use std::sync::Arc;

use explorer_common::ExplorerError;
use explorer_linux_fileops::file_ops::{NonDestructiveResolver, execute};
use explorer_model::{
    ExplorerEvent, FileOperationKind, FileOperationRequest, OperationProgress, OperationTerminal,
    RequestContext,
};

use crate::service::ServiceContext;

/// Runs on a request worker (see `dispatch::runs_on_worker`) and publishes the single
/// `OperationFinished` itself.
#[expect(
    clippy::unnecessary_wraps,
    reason = "every dispatch handler returns Result; failures are reported as typed terminals"
)]
pub(crate) fn execute_file_operation(
    service: &Arc<ServiceContext>,
    context: &RequestContext,
    request: &FileOperationRequest,
) -> Result<(), ExplorerError> {
    let outcome = run_operation(service, context, request);
    service.publish(ExplorerEvent::OperationFinished {
        context: context.clone(),
        outcome,
    });
    Ok(())
}

/// Executes `request` on the calling thread, streaming `OperationProgress`, and returns its
/// terminal (failures become `OperationTerminal::Failed`).
pub(crate) fn run_operation(
    service: &ServiceContext,
    context: &RequestContext,
    request: &FileOperationRequest,
) -> OperationTerminal {
    let mut sink = |progress: OperationProgress| {
        service.publish(ExplorerEvent::OperationProgress {
            context: context.clone(),
            progress,
        });
    };
    // `Prompt` has no in-service dialog on Linux: folders merge and files are kept side by side,
    // so nothing is overwritten without an explicit Replace (see docs/linux/L1_DECISIONS.md).
    let mut resolver = NonDestructiveResolver;
    let trash = crate::trash::trash();
    let outcome = execute(context, request, &mut sink, &mut resolver, &trash)
        .unwrap_or_else(OperationTerminal::Failed);
    if matches!(
        request.kind,
        FileOperationKind::Move { .. } | FileOperationKind::PermanentDelete { .. }
    ) {
        crate::trash::forget_removed_entries(&trash, &request.kind);
    }
    outcome
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use explorer_model::{
        ExplorerCommand, ExplorerService, FileOperationFlags, Generation, ItemDescriptor,
        LocationDescriptor, TabId,
    };

    use super::*;
    use crate::LinuxShellService;

    fn terminal(service: &LinuxShellService) -> (Vec<OperationProgress>, OperationTerminal) {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut progress = Vec::new();
        while Instant::now() < deadline {
            match service.try_recv().expect("service alive") {
                Some(ExplorerEvent::OperationProgress { progress: item, .. }) => {
                    progress.push(item)
                }
                Some(ExplorerEvent::OperationFinished { outcome, .. }) => {
                    return (progress, outcome);
                }
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        panic!("no OperationFinished");
    }

    fn copy_command(
        context: RequestContext,
        source: &std::path::Path,
        destination: &std::path::Path,
    ) -> ExplorerCommand {
        ExplorerCommand::ExecuteFileOperation {
            context,
            request: FileOperationRequest {
                kind: FileOperationKind::Copy {
                    items: vec![ItemDescriptor {
                        id: crate::filesystem_item_id(source),
                        location: LocationDescriptor::file_system(source),
                    }],
                    destination: LocationDescriptor::file_system(destination),
                },
                flags: FileOperationFlags::default(),
            },
        }
    }

    #[test]
    fn copy_streams_progress_and_finishes() {
        let root = tempfile::tempdir().expect("temp");
        std::fs::write(root.path().join("a.txt"), b"hello").expect("write");
        std::fs::create_dir(root.path().join("d")).expect("mkdir");
        let service = LinuxShellService::start().expect("start");
        let context = RequestContext::new(TabId::new(), Generation::new(1));
        service
            .submit(copy_command(
                context,
                &root.path().join("a.txt"),
                &root.path().join("d"),
            ))
            .expect("submit");
        let (progress, outcome) = terminal(&service);
        assert_eq!(outcome, OperationTerminal::Finished);
        assert_eq!(progress.last().map(|p| p.completed_bytes), Some(5));
        assert_eq!(
            std::fs::read(root.path().join("d/a.txt")).expect("copied"),
            b"hello"
        );
    }

    #[test]
    fn cancel_command_stops_a_large_copy() {
        let root = tempfile::tempdir().expect("temp");
        let big = root.path().join("big.bin");
        std::fs::File::create(&big)
            .expect("create")
            .set_len(2 << 30)
            .expect("sparse");
        std::fs::create_dir(root.path().join("d")).expect("mkdir");
        let service = LinuxShellService::start().expect("start");
        let context = RequestContext::new(TabId::new(), Generation::new(1));
        let request_id = context.request_id;
        service
            .submit(copy_command(context, &big, &root.path().join("d")))
            .expect("submit");
        // Wait for the first transferred bytes, then cancel through the protocol.
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Some(ExplorerEvent::OperationProgress { progress, .. }) =
                service.try_recv().expect("alive")
                && progress.completed_bytes > 0
            {
                break;
            }
        }
        service
            .submit(ExplorerCommand::Cancel { request_id })
            .expect("cancel");
        let (_, outcome) = terminal(&service);
        assert_eq!(outcome, OperationTerminal::Cancelled);
        assert_eq!(
            std::fs::read_dir(root.path().join("d"))
                .expect("dir")
                .count(),
            0
        );
    }
}
