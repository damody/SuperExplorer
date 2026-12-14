//! Linux search engines: availability facts and the optional plocate backend.
//! File enumeration itself is the shared `explorer_search::search_filesystem`.

use std::{
    io::{BufRead as _, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use explorer_model::{
    CancellationToken, FileEntry, FileEntryMetadata, LocationDescriptor, SearchEngineAvailability,
    SearchEngineSupport, ShellItemId,
};
use explorer_search::{Expr, matches_path};
use std::os::unix::ffi::OsStrExt as _;

/// Default plocate database written by `updatedb`.
pub const PLOCATE_DATABASE: &str = "/var/lib/plocate/plocate.db";

/// Linux engine availability. MFT is Windows-only. The index slot that is
/// Everything on Windows is served by plocate on Linux (the UI labels it
/// "plocate"), available only when plocate and its database exist. File
/// enumeration works for any local path.
pub fn engine_availability(
    location: &LocationDescriptor,
    locate_available: bool,
) -> SearchEngineAvailability {
    let local = location.path().is_some();
    SearchEngineAvailability {
        everything: if local && locate_available {
            SearchEngineSupport::Available
        } else {
            SearchEngineSupport::Unavailable
        },
        mft: SearchEngineSupport::Unavailable,
        file_enumeration: if local {
            SearchEngineSupport::Available
        } else {
            SearchEngineSupport::Unavailable
        },
    }
}

/// Localization ids explaining why an engine is disabled on Linux.
pub const LOCATE_UNSUPPORTED_HINT: &str = "settings-search-engine-unsupported-plocate";
pub const MFT_UNSUPPORTED_HINT: &str = "settings-search-engine-unsupported-mft-linux";

/// Finds `program` on `PATH`.
pub fn find_on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(program))
        .find(|candidate| {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::metadata(candidate).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

/// plocate binary when both it and its database exist.
pub fn plocate_available() -> Option<PathBuf> {
    let binary = find_on_path("plocate")?;
    Path::new(PLOCATE_DATABASE).exists().then_some(binary)
}

/// Longest literal name fragment that every match must contain, used to
/// narrow plocate. `None` when the query has no mandatory name text (for
/// example only `size:>1MB`, or terms under OR/NOT), in which case the
/// caller must enumerate.
pub fn mandatory_name_fragment(expression: &Expr) -> Option<String> {
    fn collect(expression: &Expr, fragments: &mut Vec<String>) {
        match expression {
            Expr::Text { value, .. } => {
                // Wildcards split the value into literal pieces.
                for piece in value.split(['*', '?']) {
                    if !piece.is_empty() {
                        fragments.push(piece.to_owned());
                    }
                }
            }
            Expr::Filter {
                key: explorer_search::PropertyKey::Name,
                value: explorer_search::Value::Text(value),
                ..
            } => fragments.push(value.clone()),
            Expr::And(left, right) => {
                collect(left, fragments);
                collect(right, fragments);
            }
            Expr::Filter { .. } | Expr::Not(_) | Expr::Or(..) => {}
        }
    }
    let mut fragments = Vec::new();
    collect(expression, &mut fragments);
    fragments
        .into_iter()
        .max_by_key(|fragment| fragment.chars().count())
}

/// Builds the plocate argument list (NUL-separated, case-insensitive, basename).
pub fn plocate_arguments(fragment: &str) -> Vec<String> {
    vec![
        "--null".into(),
        "--ignore-case".into(),
        "--basename".into(),
        "--".into(),
        fragment.into(),
    ]
}

/// Outcome of a plocate search.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocateOutcome {
    Finished {
        matched: usize,
    },
    Cancelled,
    /// plocate cannot answer this query; enumerate instead.
    NotApplicable(String),
    Failed(String),
}

/// Runs plocate under `root` and delivers exact matches in batches.
/// Stale index rows (deleted files) are skipped by re-reading metadata.
pub fn search_plocate(
    binary: &Path,
    root: &Path,
    expression: &Expr,
    cancellation: &CancellationToken,
    batch_size: usize,
    mut identify: impl FnMut(&Path, bool) -> Option<ShellItemId>,
    mut deliver: impl FnMut(Vec<FileEntry>) -> Result<(), ()>,
) -> LocateOutcome {
    let Some(fragment) = mandatory_name_fragment(expression) else {
        return LocateOutcome::NotApplicable("query has no mandatory name text".into());
    };
    let mut child = match Command::new(binary)
        .args(plocate_arguments(&fragment))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return LocateOutcome::Failed(format!("plocate: {error}")),
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return LocateOutcome::Failed("plocate stdout unavailable".into());
    };
    let mut reader = BufReader::new(stdout);
    let mut batch = Vec::with_capacity(batch_size.max(1));
    let mut matched = 0;
    let mut record = Vec::new();
    let finish = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
    };
    loop {
        if cancellation.is_cancelled() {
            finish(&mut child);
            return LocateOutcome::Cancelled;
        }
        record.clear();
        match reader.read_until(0, &mut record) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                finish(&mut child);
                return LocateOutcome::Failed(format!("plocate output: {error}"));
            }
        }
        if record.last() == Some(&0) {
            record.pop();
        }
        let path = Path::new(std::ffi::OsStr::from_bytes(&record));
        if !path.starts_with(root) || path == root {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(path) else {
            continue;
        };
        if !matches_path(expression, path, &metadata) {
            continue;
        }
        let is_directory = metadata.is_dir();
        let Some(id) = identify(path, is_directory) else {
            continue;
        };
        batch.push(FileEntry {
            id,
            display_name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            location: LocationDescriptor::FileSystem(path.to_owned()),
            is_container: is_directory,
            metadata: FileEntryMetadata {
                size_bytes: (!is_directory).then_some(metadata.len()),
                ..Default::default()
            },
        });
        matched += 1;
        if batch.len() >= batch_size.max(1) && deliver(std::mem::take(&mut batch)).is_err() {
            finish(&mut child);
            return LocateOutcome::Failed("result channel closed".into());
        }
    }
    let status = child.wait();
    if !batch.is_empty() && deliver(batch).is_err() {
        return LocateOutcome::Failed("result channel closed".into());
    }
    match status {
        // plocate exits 1 when nothing matched.
        Ok(status) if status.success() || status.code() == Some(1) => {
            LocateOutcome::Finished { matched }
        }
        Ok(status) => LocateOutcome::Failed(format!("plocate exited with {status}")),
        Err(error) => LocateOutcome::Failed(format!("plocate wait: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use explorer_search::parse;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn engine_availability_disables_windows_engines() {
        let local = engine_availability(&LocationDescriptor::FileSystem("/home".into()), false);
        assert!(!local.everything.is_available());
        assert!(
            engine_availability(&LocationDescriptor::FileSystem("/home".into()), true)
                .everything
                .is_available()
        );
        assert!(!local.mft.is_available());
        assert!(local.file_enumeration.is_available());
        assert_eq!(
            local.resolve(explorer_model::SearchEnginePreference::Everything),
            explorer_model::SearchEnginePreference::FileEnumeration
        );
        let virtual_location = engine_availability(
            &LocationDescriptor::ParsingName("shell:MyComputerFolder".into()),
            true,
        );
        assert!(!virtual_location.any_available());
    }

    #[test]
    fn extracts_mandatory_fragments() {
        assert_eq!(
            mandatory_name_fragment(&parse("report").unwrap()).as_deref(),
            Some("report")
        );
        assert_eq!(
            mandatory_name_fragment(&parse("*.backup.tar size:>1MB").unwrap()).as_deref(),
            Some(".backup.tar")
        );
        assert_eq!(mandatory_name_fragment(&parse("size:>1MB").unwrap()), None);
        assert_eq!(mandatory_name_fragment(&parse("a OR b").unwrap()), None);
    }

    #[test]
    fn plocate_arguments_end_options() {
        assert_eq!(
            plocate_arguments("-x"),
            ["--null", "--ignore-case", "--basename", "--", "-x"]
        );
    }

    #[test]
    fn fake_plocate_results_are_filtered_and_revalidated() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/report.txt"), "abc").unwrap();
        std::fs::write(root.join("report.md"), "").unwrap();
        let script = temp.path().join("fake-plocate");
        // Emits one live hit, one stale hit, one hit outside root, one non-matching type.
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\0' '{0}/sub/report.txt' '{0}/gone/report.txt' '/elsewhere/report.txt' '{0}/report.md'\nexit 0\n",
                root.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let expression = parse("report type:txt").unwrap();
        let mut hits = Vec::new();
        let outcome = search_plocate(
            &script,
            &root,
            &expression,
            &CancellationToken::default(),
            1,
            |path, _| ShellItemId::from_provider_bytes(path.to_string_lossy().as_bytes().to_vec()),
            |batch| {
                hits.extend(batch);
                Ok(())
            },
        );
        assert_eq!(outcome, LocateOutcome::Finished { matched: 1 });
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].display_name, "report.txt");
        assert_eq!(hits[0].metadata.size_bytes, Some(3));
    }
}
