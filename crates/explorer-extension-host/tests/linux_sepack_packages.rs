//! Imports, validates, seals, and activates the official plugins packed for Linux by
//! `scripts/linux/build-plugins.sh`, using isolated state roots.
//!
//! ```sh
//! scripts/linux/build-plugins.sh
//! SUPEREXPLORER_TEST_SEPACK_DIR=$PWD/target/linux-plugins cargo test -p explorer-extension-host \
//!     --features integration-test-support --test linux_sepack_packages -- --ignored --nocapture
//! ```
#![cfg(all(target_os = "linux", feature = "integration-test-support"))]

use std::path::PathBuf;

use explorer_extension_host::{ExtensionHost, ExtensionHostConfigV1, LocalDeveloperModeV1};

#[test]
#[ignore = "needs packages from scripts/linux/build-plugins.sh (see module docs)"]
fn official_linux_packages_are_admitted_and_their_libraries_load() {
    let directory = std::env::var_os("SUPEREXPLORER_TEST_SEPACK_DIR")
        .map(PathBuf::from)
        .expect("SUPEREXPLORER_TEST_SEPACK_DIR names the .sepack directory");
    let mut archives = std::fs::read_dir(&directory)
        .expect("read package directory")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "sepack")
        })
        .collect::<Vec<_>>();
    archives.sort();
    assert!(
        !archives.is_empty(),
        "no .sepack files in {}",
        directory.display()
    );

    let state = tempfile::tempdir().expect("state root");
    let developer = tempfile::tempdir().expect("developer root");
    let config = ExtensionHostConfigV1::default()
        .with_integration_test_state_root(state.path().to_path_buf())
        .with_integration_test_local_developer_root(developer.path().to_path_buf())
        .with_local_developer_mode(LocalDeveloperModeV1::Enabled)
        .with_local_developer_archives(archives.clone());
    let mut host = ExtensionHost::with_config(config);
    host.start().expect("start host with Linux packages");

    for diagnostic in host.startup_diagnostics() {
        eprintln!("startup diagnostic: {diagnostic:?}");
    }
    let mut discovered = host.discovered_package_ids().to_vec();
    discovered.sort();
    eprintln!("discovered: {discovered:?}");
    for admission in host.startup_admissions() {
        eprintln!(
            "admitted {} {} roots={} features={}",
            admission.package_id,
            admission.package_version,
            admission.root_count,
            admission.activated_feature_count
        );
    }
    assert_eq!(
        discovered.len(),
        archives.len(),
        "every package validates and seals"
    );
    // Native lifecycle admission may still report gate diagnostics for packages whose UI
    // contributions the application composes directly from `startup_plugin_dlls` (identical on
    // Windows); validation failures would mean the package itself is broken.
    assert!(
        !host.startup_diagnostics().iter().any(|diagnostic| matches!(
            diagnostic.code(),
            explorer_extension_host::ExtensionStartupDiagnosticCodeV1::ValidationRejected
        )),
        "every package passes validation"
    );
    let libraries = host.startup_plugin_dlls().len();
    eprintln!("sealed native libraries: {libraries}");
    assert_eq!(
        libraries,
        archives.len(),
        "each package contributes one sealed .so"
    );
    // The application loads these sealed payloads as visual-column/size-map runtimes.
    for library in host.startup_plugin_dlls().to_vec() {
        let runtime = host
            .load_single_plugin_visual_column_runtime(&library)
            .unwrap_or_else(|error| panic!("load {}: {error}", library.display()));
        drop(runtime);
    }
    host.shutdown();
}
