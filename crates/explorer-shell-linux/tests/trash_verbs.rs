//! The trash's canonical verbs through the public `LinuxShellService` protocol: listing,
//! restore (`undelete`) and empty (`empty`). Runs in its own test binary because it points
//! `XDG_DATA_HOME` at a temporary trash.
#![cfg(target_os = "linux")]

use std::{
    fs, thread,
    time::{Duration, Instant},
};

use explorer_linux_fileops::trash::Trash;
use explorer_model::{
    ContextMenuColorScheme, ContextMenuInvocationProfile, ContextMenuOutcome, ContextMenuRequest,
    ExplorerCommand, ExplorerEvent, ExplorerService as _, Generation, ItemDescriptor,
    LocationDescriptor, MenuPoint, NamespaceCapabilities, RequestContext, ShellContextMenuTarget,
    TabId,
};
use explorer_shell_linux::{LinuxShellService, filesystem_item_id};

const TRASH: &str = "shell:RecycleBinFolder";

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

fn verb_request(target: ShellContextMenuTarget, verb: &str) -> ContextMenuRequest {
    ContextMenuRequest {
        target,
        owner_window: 0,
        point: MenuPoint { x: 0, y: 0 },
        keyboard_invoked: true,
        invocation_profile: ContextMenuInvocationProfile::Explorer,
        color_scheme: ContextMenuColorScheme::Light,
        immersive_native_context_menus: false,
        paste_available: false,
        open_file_location: false,
        close_lock_owners: false,
        requested_verb: Some(verb.to_owned()),
        deadline_ms: 10_000,
    }
}

fn run_verb(service: &LinuxShellService, target: ShellContextMenuTarget, verb: &str) {
    service
        .submit(ExplorerCommand::ShowContextMenu {
            context: RequestContext::new(TabId::new(), Generation::new(1)),
            request: verb_request(target, verb),
        })
        .expect("submit");
    let events = collect_until(service, |event| {
        matches!(event, ExplorerEvent::ContextMenuFinished { .. })
    });
    assert!(
        matches!(
            events.last(),
            Some(ExplorerEvent::ContextMenuFinished {
                outcome: ContextMenuOutcome::Invoked { .. },
                ..
            })
        ),
        "{verb}: {events:?}"
    );
}

#[test]
fn trash_rows_restore_and_empty_through_the_service() {
    let temp = tempfile::tempdir().expect("temp dir");
    let data_home = temp.path().join("data");
    fs::create_dir_all(&data_home).expect("data home");
    // Only test in this binary, so no other thread reads the environment concurrently.
    #[allow(unsafe_code, reason = "single-threaded setup before the service starts")]
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &data_home);
    }
    let folder = temp.path().join("work");
    fs::create_dir_all(&folder).expect("work folder");
    let kept = folder.join("回來.txt");
    let dropped = folder.join("gone.txt");
    fs::write(&kept, b"kept").expect("write");
    fs::write(&dropped, b"gone").expect("write");
    let trash = Trash::from_env().expect("trash");
    let kept_item = trash.trash(&kept).expect("trash kept");
    trash.trash(&dropped).expect("trash dropped");
    assert!(!kept.exists() && !dropped.exists());

    let service = LinuxShellService::start().expect("start");
    service
        .submit(ExplorerCommand::Navigate {
            context: RequestContext::new(TabId::new(), Generation::new(1)),
            location: LocationDescriptor::ParsingName(TRASH.into()),
        })
        .expect("submit");
    let events = collect_until(&service, ExplorerEvent::is_terminal);
    let rows = events
        .iter()
        .filter_map(|event| match event {
            ExplorerEvent::DirectoryBatch { entries, .. } => Some(entries),
            _ => None,
        })
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2, "{events:?}");
    let row = rows
        .iter()
        .find(|row| row.display_name == "回來.txt")
        .expect("original name shown");
    let capabilities = row.metadata.namespace_capabilities;
    assert!(capabilities.contains(NamespaceCapabilities::RESTORE));
    assert!(capabilities.contains(NamespaceCapabilities::DELETE));
    assert!(!capabilities.contains(NamespaceCapabilities::RENAME));
    assert!(explorer_shell_linux::is_trashed_item(
        row.location.path().expect("stored file path")
    ));

    let stored = kept_item.files_path();
    run_verb(
        &service,
        ShellContextMenuTarget::Items {
            parent: LocationDescriptor::ParsingName(TRASH.into()),
            items: vec![ItemDescriptor {
                id: filesystem_item_id(&stored),
                location: LocationDescriptor::file_system(&stored),
            }],
        },
        "undelete",
    );
    assert_eq!(fs::read(&kept).expect("restored"), b"kept");
    assert!(!stored.exists());
    assert_eq!(trash.list().len(), 1);

    run_verb(
        &service,
        ShellContextMenuTarget::Background {
            parent: LocationDescriptor::ParsingName(TRASH.into()),
        },
        "empty",
    );
    assert!(trash.is_empty());
    assert!(!dropped.exists());
    assert!(kept.exists(), "emptying never touches restored files");
}
