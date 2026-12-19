use std::time::{Duration, SystemTime};

use explorer_model::{FileOperationFlags, Generation, ShellItemId, TabId};

use super::*;

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    trash: Trash,
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("w");
    fs::create_dir(&root).unwrap();
    let trash = Trash::new(
        temp.path().join("Trash"),
        fs::metadata("/proc/self").unwrap().uid(),
    )
    .with_mount_points(Vec::new());
    Fixture {
        _temp: temp,
        root,
        trash,
    }
}

fn item(path: &Path) -> ItemDescriptor {
    ItemDescriptor {
        id: ShellItemId::from_provider_bytes(path.as_os_str().as_bytes().to_vec()).unwrap(),
        location: LocationDescriptor::file_system(path),
    }
}

fn context() -> RequestContext {
    RequestContext::new(TabId::new(), Generation::default())
}

fn request(kind: FileOperationKind, conflict: ConflictDecision) -> FileOperationRequest {
    FileOperationRequest {
        kind,
        flags: FileOperationFlags {
            conflict,
            ..FileOperationFlags::default()
        },
    }
}

fn run(
    fixture: &Fixture,
    kind: FileOperationKind,
    conflict: ConflictDecision,
) -> (
    Result<OperationTerminal, ExplorerError>,
    Vec<OperationProgress>,
) {
    let mut events = Vec::new();
    let mut sink = |progress| events.push(progress);
    let result = execute(
        &context(),
        &request(kind, conflict),
        &mut sink,
        &mut NonDestructiveResolver,
        &fixture.trash,
    );
    (result, events)
}

fn copy(items: &[&Path], destination: &Path) -> FileOperationKind {
    FileOperationKind::Copy {
        items: items.iter().map(|path| item(path)).collect(),
        destination: LocationDescriptor::file_system(destination),
    }
}

fn move_kind(items: &[&Path], destination: &Path) -> FileOperationKind {
    FileOperationKind::Move {
        items: items.iter().map(|path| item(path)).collect(),
        destination: LocationDescriptor::file_system(destination),
    }
}

#[test]
fn copy_tree_preserves_mode_times_and_symlinks() {
    let fixture = fixture();
    let source = fixture.root.join("src");
    fs::create_dir_all(source.join("sub")).unwrap();
    fs::write(source.join("sub/a.txt"), b"data").unwrap();
    fs::set_permissions(source.join("sub/a.txt"), fs::Permissions::from_mode(0o640)).unwrap();
    std::os::unix::fs::symlink("sub/a.txt", source.join("link")).unwrap();
    std::os::unix::fs::symlink("/nonexistent/target", source.join("dangling")).unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    File::options()
        .write(true)
        .open(source.join("sub/a.txt"))
        .unwrap()
        .set_times(FileTimes::new().set_modified(old).set_accessed(old))
        .unwrap();
    fs::set_permissions(source.join("sub"), fs::Permissions::from_mode(0o555)).unwrap();
    let destination = fixture.root.join("dst");
    fs::create_dir(&destination).unwrap();

    let (result, events) = run(
        &fixture,
        copy(&[&source], &destination),
        ConflictDecision::Prompt,
    );
    assert_eq!(result.unwrap(), OperationTerminal::Finished);
    let copied = destination.join("src");
    assert_eq!(fs::read(copied.join("sub/a.txt")).unwrap(), b"data");
    let file_metadata = fs::metadata(copied.join("sub/a.txt")).unwrap();
    assert_eq!(file_metadata.mode() & 0o777, 0o640);
    assert_eq!(file_metadata.modified().unwrap(), old);
    assert_eq!(
        fs::metadata(copied.join("sub")).unwrap().mode() & 0o777,
        0o555
    );
    assert_eq!(
        fs::read_link(copied.join("link")).unwrap(),
        Path::new("sub/a.txt")
    );
    assert_eq!(
        fs::read_link(copied.join("dangling")).unwrap(),
        Path::new("/nonexistent/target")
    );
    assert!(source.join("sub/a.txt").exists(), "copy keeps the source");

    assert_eq!(
        events.first().unwrap().phase,
        TransferProgressPhase::Preparing
    );
    let last = events.last().unwrap();
    assert_eq!(last.phase, TransferProgressPhase::Finalizing);
    assert_eq!(last.total_bytes, Some(4));
    assert_eq!(last.completed_bytes, 4);
    assert_eq!((last.completed_items, last.total_items), (1, 1));
    assert!(fs::read_dir(copied.join("sub")).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(PART_SUFFIX)
    }));
    fs::set_permissions(source.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(copied.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn copy_into_same_folder_creates_numbered_sibling() {
    let fixture = fixture();
    let file = fixture.root.join("a.txt");
    fs::write(&file, b"1").unwrap();
    let (result, _) = run(
        &fixture,
        copy(&[&file], &fixture.root),
        ConflictDecision::Prompt,
    );
    assert_eq!(result.unwrap(), OperationTerminal::Finished);
    assert_eq!(fs::read(fixture.root.join("a_1.txt")).unwrap(), b"1");
    let (result, _) = run(
        &fixture,
        copy(&[&file], &fixture.root),
        ConflictDecision::Prompt,
    );
    result.unwrap();
    assert!(fixture.root.join("a_2.txt").exists());
}

#[test]
fn conflict_decisions_skip_replace_keep_both() {
    let fixture = fixture();
    let source_dir = fixture.root.join("s");
    let destination = fixture.root.join("d");
    fs::create_dir_all(&source_dir).unwrap();
    fs::create_dir_all(&destination).unwrap();
    let source = source_dir.join("f.txt");
    fs::write(&source, b"new").unwrap();
    fs::write(destination.join("f.txt"), b"old").unwrap();

    let (result, _) = run(
        &fixture,
        copy(&[&source], &destination),
        ConflictDecision::Skip,
    );
    let OperationTerminal::Partial { outcomes } = result.unwrap() else {
        panic!("skip reports a partial terminal like Windows");
    };
    assert_eq!(outcomes[0].result, OperationItemResult::Skipped);
    assert_eq!(fs::read(destination.join("f.txt")).unwrap(), b"old");

    let (result, _) = run(
        &fixture,
        copy(&[&source], &destination),
        ConflictDecision::KeepBoth,
    );
    assert_eq!(result.unwrap(), OperationTerminal::Finished);
    assert_eq!(fs::read(destination.join("f_1.txt")).unwrap(), b"new");

    // Prompt with the non-interactive resolver also keeps both.
    let (result, _) = run(
        &fixture,
        copy(&[&source], &destination),
        ConflictDecision::Prompt,
    );
    result.unwrap();
    assert!(destination.join("f_2.txt").exists());

    let (result, _) = run(
        &fixture,
        copy(&[&source], &destination),
        ConflictDecision::Replace,
    );
    assert_eq!(result.unwrap(), OperationTerminal::Finished);
    assert_eq!(fs::read(destination.join("f.txt")).unwrap(), b"new");
}

#[test]
fn replace_merges_folders_and_replaces_type_mismatch() {
    let fixture = fixture();
    let source = fixture.root.join("s/proj");
    let destination = fixture.root.join("d");
    fs::create_dir_all(source.join("inner")).unwrap();
    fs::write(source.join("inner/new.txt"), b"n").unwrap();
    fs::write(source.join("same.txt"), b"source").unwrap();
    fs::write(source.join("was_dir"), b"file now").unwrap();
    fs::create_dir_all(destination.join("proj/inner")).unwrap();
    fs::write(destination.join("proj/inner/keep.txt"), b"k").unwrap();
    fs::write(destination.join("proj/same.txt"), b"dest").unwrap();
    fs::create_dir_all(destination.join("proj/was_dir/x")).unwrap();

    let (result, _) = run(
        &fixture,
        move_kind(&[&source], &destination),
        ConflictDecision::Replace,
    );
    assert_eq!(result.unwrap(), OperationTerminal::Finished);
    let merged = destination.join("proj");
    assert_eq!(fs::read(merged.join("inner/new.txt")).unwrap(), b"n");
    assert_eq!(fs::read(merged.join("inner/keep.txt")).unwrap(), b"k");
    assert_eq!(fs::read(merged.join("same.txt")).unwrap(), b"source");
    assert_eq!(fs::read(merged.join("was_dir")).unwrap(), b"file now");
    assert!(
        !source.exists(),
        "a fully merged move removes the source folder"
    );
}

#[test]
fn prompt_resolver_can_cancel_and_skip() {
    struct Answers(Vec<ConflictResolution>);
    impl ConflictResolver for Answers {
        fn resolve(&mut self, _: &Conflict) -> ConflictResolution {
            self.0.remove(0)
        }
    }
    let fixture = fixture();
    let destination = fixture.root.join("d");
    fs::create_dir(&destination).unwrap();
    let a = fixture.root.join("a");
    let b = fixture.root.join("b");
    for path in [&a, &b] {
        fs::write(path, b"src").unwrap();
        fs::write(destination.join(path.file_name().unwrap()), b"dst").unwrap();
    }
    let mut sink = |_| {};
    let terminal = execute(
        &context(),
        &request(copy(&[&a, &b], &destination), ConflictDecision::Prompt),
        &mut sink,
        &mut Answers(vec![ConflictResolution::Skip, ConflictResolution::Cancel]),
        &fixture.trash,
    )
    .unwrap();
    assert_eq!(terminal, OperationTerminal::Cancelled);
    assert_eq!(fs::read(destination.join("a")).unwrap(), b"dst");
    assert_eq!(fs::read(destination.join("b")).unwrap(), b"dst");
}

#[test]
fn move_same_filesystem_renames_and_reports_destination() {
    let fixture = fixture();
    let file = fixture.root.join("m.bin");
    fs::write(&file, vec![7_u8; 10_000]).unwrap();
    let inode = fs::metadata(&file).unwrap().ino();
    let destination = fixture.root.join("into");
    fs::create_dir(&destination).unwrap();
    let (result, _) = run(
        &fixture,
        move_kind(&[&file], &destination),
        ConflictDecision::Prompt,
    );
    assert_eq!(result.unwrap(), OperationTerminal::Finished);
    assert!(!file.exists());
    assert_eq!(
        fs::metadata(destination.join("m.bin")).unwrap().ino(),
        inode
    );
}

#[test]
fn move_into_own_subfolder_is_refused() {
    let fixture = fixture();
    let folder = fixture.root.join("p");
    fs::create_dir_all(folder.join("child")).unwrap();
    let (result, _) = run(
        &fixture,
        move_kind(&[&folder], &folder.join("child")),
        ConflictDecision::Prompt,
    );
    assert_eq!(result.unwrap_err().kind, ExplorerErrorKind::Input);
    assert!(folder.join("child").exists());
}

#[test]
fn cancellation_stops_large_copy_and_removes_partial_file() {
    let fixture = fixture();
    let big = fixture.root.join("big.bin");
    let file = File::create(&big).unwrap();
    file.set_len(64 * 1024 * 1024).unwrap();
    drop(file);
    let destination = fixture.root.join("d");
    fs::create_dir(&destination).unwrap();
    let context = context();
    let token = context.cancellation.clone();
    let mut sink = |progress: OperationProgress| {
        if progress.completed_bytes > 0 {
            token.cancel();
        }
    };
    let terminal = execute(
        &context,
        &request(copy(&[&big], &destination), ConflictDecision::Prompt),
        &mut sink,
        &mut NonDestructiveResolver,
        &fixture.trash,
    )
    .unwrap();
    assert_eq!(terminal, OperationTerminal::Cancelled);
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
}

#[test]
fn multi_item_failures_are_partial_and_single_failure_is_error() {
    let fixture = fixture();
    let good = fixture.root.join("good");
    fs::write(&good, b"1").unwrap();
    let missing = fixture.root.join("missing");
    let destination = fixture.root.join("d");
    fs::create_dir(&destination).unwrap();
    let (result, _) = run(
        &fixture,
        copy(&[&good, &missing], &destination),
        ConflictDecision::Prompt,
    );
    let OperationTerminal::Partial { outcomes } = result.unwrap() else {
        panic!("expected partial");
    };
    assert_eq!(outcomes[0].result, OperationItemResult::Succeeded);
    assert!(matches!(outcomes[1].result, OperationItemResult::Failed(_)));
    let (result, _) = run(
        &fixture,
        copy(&[&missing], &destination),
        ConflictDecision::Prompt,
    );
    assert_eq!(result.unwrap_err().kind, ExplorerErrorKind::Availability);
}

#[test]
fn recycle_and_permanent_delete() {
    let fixture = fixture();
    let a = fixture.root.join("a");
    let tree = fixture.root.join("tree");
    fs::write(&a, b"1").unwrap();
    fs::create_dir_all(tree.join("x/y")).unwrap();
    std::os::unix::fs::symlink(&a, tree.join("x/link-to-a")).unwrap();
    let (result, _) = run(
        &fixture,
        FileOperationKind::RecycleDelete {
            items: vec![item(&a)],
        },
        ConflictDecision::Prompt,
    );
    assert_eq!(result.unwrap(), OperationTerminal::Finished);
    assert!(!a.exists());
    assert_eq!(fixture.trash.list().len(), 1);

    let (result, _) = run(
        &fixture,
        FileOperationKind::PermanentDelete {
            items: vec![item(&tree)],
            confirmed: false,
        },
        ConflictDecision::Prompt,
    );
    assert_eq!(result.unwrap_err().kind, ExplorerErrorKind::Cancellation);
    let (result, _) = run(
        &fixture,
        FileOperationKind::PermanentDelete {
            items: vec![item(&tree)],
            confirmed: true,
        },
        ConflictDecision::Prompt,
    );
    assert_eq!(result.unwrap(), OperationTerminal::Finished);
    assert!(!tree.exists());
    assert_eq!(
        fixture.trash.list().len(),
        1,
        "symlink target is not followed"
    );
}

#[test]
fn rename_create_mode_and_link() {
    let fixture = fixture();
    let file = fixture.root.join("old.txt");
    fs::write(&file, b"1").unwrap();
    fs::write(fixture.root.join("taken.txt"), b"2").unwrap();
    let rename = |name: &str| FileOperationKind::Rename {
        item: item(&file),
        new_name: name.to_owned(),
    };
    let (result, _) = run(&fixture, rename("a/b"), ConflictDecision::Prompt);
    assert_eq!(result.unwrap_err().kind, ExplorerErrorKind::Input);
    let (result, _) = run(&fixture, rename("taken.txt"), ConflictDecision::Prompt);
    assert_eq!(result.unwrap_err().kind, ExplorerErrorKind::Conflict);
    let (result, _) = run(&fixture, rename("新名稱.txt"), ConflictDecision::Prompt);
    assert_eq!(result.unwrap(), OperationTerminal::Finished);
    let renamed = fixture.root.join("新名稱.txt");
    assert!(renamed.exists());

    let (result, _) = run(
        &fixture,
        FileOperationKind::SetUnixMode {
            item: item(&renamed),
            mode: 0o100_600,
        },
        ConflictDecision::Prompt,
    );
    result.unwrap();
    assert_eq!(fs::metadata(&renamed).unwrap().mode() & 0o777, 0o600);

    let parent = LocationDescriptor::file_system(&fixture.root);
    let (result, _) = run(
        &fixture,
        FileOperationKind::CreateFolder {
            parent: parent.clone(),
            name: "新增資料夾".to_owned(),
        },
        ConflictDecision::Prompt,
    );
    result.unwrap();
    assert!(fixture.root.join("新增資料夾").is_dir());
    let (result, _) = run(
        &fixture,
        FileOperationKind::CreateItem {
            parent,
            name: "n.txt".to_owned(),
            recipe: ShellNewItemRecipe::Data(b"hi".to_vec()),
        },
        ConflictDecision::Prompt,
    );
    result.unwrap();
    assert_eq!(fs::read(fixture.root.join("n.txt")).unwrap(), b"hi");

    let (result, _) = run(
        &fixture,
        FileOperationKind::CreateShortcut {
            items: vec![item(&renamed)],
            destination: None,
        },
        ConflictDecision::Prompt,
    );
    result.unwrap();
    assert_eq!(
        fs::read_link(fixture.root.join("Link to 新名稱.txt")).unwrap(),
        renamed
    );
}

#[test]
fn copy_tree_then_remove_moves_everything() {
    let fixture = fixture();
    let source = fixture.root.join("s");
    fs::create_dir_all(source.join("a")).unwrap();
    fs::write(source.join("a/f"), b"1").unwrap();
    copy_tree_then_remove(&source, &fixture.root.join("t")).unwrap();
    assert!(!source.exists());
    assert_eq!(fs::read(fixture.root.join("t/a/f")).unwrap(), b"1");
}

#[test]
fn numbered_names_match_windows_adapter() {
    let fixture = fixture();
    let folder = fixture.root.join("dir.v2");
    fs::create_dir(&folder).unwrap();
    assert_eq!(numbered_copy_name(&folder, 3), "dir.v2_3");
    assert_eq!(
        numbered_copy_name(Path::new("/x/a.tar.gz"), 1),
        "a.tar_1.gz"
    );
    assert_eq!(numbered_copy_name(Path::new("/x/.bashrc"), 1), ".bashrc_1");
    assert_eq!(numbered_copy_name(Path::new("/x/noext"), 2), "noext_2");
}
