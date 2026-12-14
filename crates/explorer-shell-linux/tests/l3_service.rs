//! L3 commands through the public `LinuxShellService` protocol: namespace
//! roots, search, and lock owners.
#![cfg(target_os = "linux")]

use std::{
    thread,
    time::{Duration, Instant},
};

use explorer_model::{
    ExplorerCommand, ExplorerEvent, ExplorerService as _, Generation, LocationDescriptor,
    LockOwnerCloseRequest, LockOwnerCloseResult, LockOwnerCloseTerminal, LockOwnerDiscoveryRequest,
    LockOwnerDiscoveryTerminal, RequestContext, SearchBackend, SearchEnginePreference, SearchInput,
    SearchTerminal, TabId,
};
use explorer_shell_linux::LinuxShellService;

fn collect_until(
    service: &LinuxShellService,
    done: impl Fn(&ExplorerEvent) -> bool,
) -> Vec<ExplorerEvent> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut events = Vec::new();
    while Instant::now() < deadline {
        match service.try_recv().expect("service alive") {
            Some(event) => {
                let finished = done(&event);
                events.push(event);
                if finished {
                    return events;
                }
            }
            None => thread::sleep(Duration::from_millis(5)),
        }
    }
    panic!("no terminal event within 20s: {events:?}");
}

fn context() -> RequestContext {
    RequestContext::new(TabId::new(), Generation::new(1))
}

#[test]
fn this_pc_lists_root_mount_with_capacity() {
    let service = LinuxShellService::start().expect("start");
    service
        .submit(ExplorerCommand::Navigate {
            context: context(),
            location: LocationDescriptor::ParsingName("shell:MyComputerFolder".into()),
        })
        .expect("submit");
    let events = collect_until(&service, ExplorerEvent::is_terminal);
    assert!(
        matches!(events.last(), Some(ExplorerEvent::DirectoryFinished { .. })),
        "{events:?}"
    );
    let root = events
        .iter()
        .filter_map(|event| match event {
            ExplorerEvent::DirectoryBatch { entries, .. } => Some(entries),
            _ => None,
        })
        .flatten()
        .find(|entry| entry.location.path() == Some(std::path::Path::new("/")))
        .expect("root mount listed");
    let drive = root.metadata.drive.as_ref().expect("drive metadata");
    assert!(drive.total_bytes.unwrap_or(0) > 0);
}

#[test]
fn windows_only_namespace_reports_failure() {
    let service = LinuxShellService::start().expect("start");
    service
        .submit(ExplorerCommand::Navigate {
            context: context(),
            location: LocationDescriptor::ParsingName("shell:Libraries".into()),
        })
        .expect("submit");
    let events = collect_until(&service, ExplorerEvent::is_terminal);
    assert!(matches!(events.last(), Some(ExplorerEvent::Failed { .. })));
}

#[test]
fn enumeration_search_finds_nested_match_and_finishes() {
    let root = tempfile::tempdir().expect("temp dir");
    std::fs::create_dir_all(root.path().join("a/b")).expect("mkdir");
    std::fs::write(root.path().join("a/b/needle.txt"), b"x").expect("write");
    std::fs::write(root.path().join("a/hay.txt"), b"x").expect("write");
    let service = LinuxShellService::start().expect("start");
    service
        .submit(ExplorerCommand::StartSearch {
            context: context(),
            location: LocationDescriptor::file_system(root.path()),
            input: SearchInput::new("needle"),
            engine: SearchEnginePreference::FileEnumeration,
        })
        .expect("submit");
    let events = collect_until(&service, ExplorerEvent::is_terminal);
    assert!(matches!(
        events.last(),
        Some(ExplorerEvent::SearchFinished {
            outcome: SearchTerminal::Finished,
            ..
        })
    ));
    let names: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            ExplorerEvent::SearchBatch {
                entries, source, ..
            } => {
                assert_eq!(*source, SearchBackend::FileSystemFallback);
                Some(entries)
            }
            _ => None,
        })
        .flatten()
        .map(|entry| entry.display_name.clone())
        .collect();
    assert_eq!(names, ["needle.txt"]);
}

#[test]
fn mft_preference_falls_back_to_enumeration_on_linux() {
    let root = tempfile::tempdir().expect("temp dir");
    std::fs::write(root.path().join("x.txt"), b"x").expect("write");
    let service = LinuxShellService::start().expect("start");
    service
        .submit(ExplorerCommand::StartSearch {
            context: context(),
            location: LocationDescriptor::file_system(root.path()),
            input: SearchInput::new("x"),
            engine: SearchEnginePreference::Mft,
        })
        .expect("submit");
    let events = collect_until(&service, ExplorerEvent::is_terminal);
    assert!(matches!(
        events.last(),
        Some(ExplorerEvent::SearchFinished {
            outcome: SearchTerminal::Finished,
            ..
        })
    ));
}

#[test]
fn lock_owners_are_discovered_and_closed() {
    let root = tempfile::tempdir().expect("temp dir");
    let file = root.path().join("held.log");
    std::fs::write(&file, b"x").expect("write");
    let mut child = std::process::Command::new("tail")
        .arg("-f")
        .arg(&file)
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("spawn tail");
    let resources = vec![LocationDescriptor::file_system(&file)];
    let service = LinuxShellService::start().expect("start");
    let deadline = Instant::now() + Duration::from_secs(10);
    let owner = loop {
        service
            .submit(ExplorerCommand::DiscoverLockOwners {
                context: context(),
                request: LockOwnerDiscoveryRequest {
                    resources: resources.clone(),
                },
            })
            .expect("submit");
        let events = collect_until(&service, ExplorerEvent::is_terminal);
        if let Some(ExplorerEvent::LockOwnersDiscovered {
            outcome: LockOwnerDiscoveryTerminal::Ready(owners),
            ..
        }) = events.last()
            && let Some(owner) = owners
                .iter()
                .find(|owner| owner.identity.process_id == child.id())
        {
            break owner.clone();
        }
        assert!(
            Instant::now() < deadline,
            "tail never showed up as an owner"
        );
        thread::sleep(Duration::from_millis(50));
    };
    service
        .submit(ExplorerCommand::CloseLockOwners {
            context: context(),
            request: LockOwnerCloseRequest {
                resources,
                owners: vec![owner.identity],
            },
        })
        .expect("submit");
    let events = collect_until(&service, ExplorerEvent::is_terminal);
    match events.last() {
        Some(ExplorerEvent::LockOwnersClosed {
            outcome: LockOwnerCloseTerminal::Closed(outcomes),
            ..
        }) => assert_eq!(outcomes[0].result, LockOwnerCloseResult::Closed),
        other => panic!("unexpected close terminal: {other:?}"),
    }
    let _ = child.wait();
}
