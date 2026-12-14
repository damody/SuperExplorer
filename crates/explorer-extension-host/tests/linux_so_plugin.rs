//! Loads real SDK plugins built as Linux `.so` files through the production loader.
//!
//! Build them first, then point the test at the output directory:
//!
//! ```sh
//! cargo build --release --manifest-path sdk/fixtures/rust-folder-size-visual-column/Cargo.toml \
//!     --target-dir target/linux-plugins-build --target x86_64-unknown-linux-gnu
//! SUPEREXPLORER_TEST_PLUGIN_DIR=$PWD/target/linux-plugins-build/x86_64-unknown-linux-gnu/release \
//!     cargo test -p explorer-extension-host --test linux_so_plugin -- --ignored
//! ```
#![cfg(target_os = "linux")]

use std::path::PathBuf;

use explorer_extension_host::{ExtensionHost, SinglePluginLoadErrorV1};

fn plugin(name: &str) -> PathBuf {
    let dir = std::env::var_os("SUPEREXPLORER_TEST_PLUGIN_DIR")
        .map(PathBuf::from)
        .expect("SUPEREXPLORER_TEST_PLUGIN_DIR names the built plugin directory");
    dir.join(name)
}

#[test]
#[ignore = "needs SDK plugins built as .so (see module docs)"]
fn folder_size_visual_column_so_loads_and_registers() {
    let mut host = ExtensionHost::new();
    host.start().expect("start extension host");
    let path = plugin("librust_folder_size_visual_column.so");
    let summary = host
        .load_single_plugin_dll(&path)
        .unwrap_or_else(|error| panic!("load {}: {error}", path.display()));
    assert!(
        !format!("{summary:?}").is_empty(),
        "registration summary is produced"
    );
    let runtime = host
        .load_single_plugin_visual_column_runtime(&path)
        .unwrap_or_else(|error| panic!("visual column runtime {}: {error}", path.display()));
    drop(runtime);

    // Path policy: absolute `.so` only. (One test: the native lifecycle owner is process-wide.)
    assert!(matches!(
        host.load_single_plugin_dll(std::path::Path::new("relative.so")),
        Err(SinglePluginLoadErrorV1::PathMustBeAbsolute)
    ));
    let scratch = std::env::temp_dir().join(format!("se-plugin-{}.dll", std::process::id()));
    std::fs::copy(&path, &scratch).expect("copy plugin under a .dll name");
    let result = host.load_single_plugin_visual_column_runtime(&scratch);
    let _ = std::fs::remove_file(&scratch);
    assert!(matches!(
        result,
        Err(SinglePluginLoadErrorV1::PathMustBeDll)
    ));
    host.shutdown();
}
