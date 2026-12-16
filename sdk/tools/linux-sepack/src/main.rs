//! Linux counterpart of `sdk/scripts/package-plugin.ps1` for local-developer packages.
//!
//! ```text
//! superexplorer-linux-sepack --project <plugin dir> --library <lib*.so> --output <id>.sepack
//!     [--bundle-id <id>] [--target <triple>]
//! ```
//!
//! The Windows release pipeline (sealed Cargo authority, signing, offline SBOM gates) stays
//! Windows-only. This tool produces the same *unsigned local-developer* package the host already
//! imports from the installation `plugins` directory:
//!
//! * `manifest.json`: package manifest v1 synthesized from `plugin-project.json` exactly like
//!   `superexplorer-plugin-tooling` does, except `sdk.target` is the Linux triple. That field is
//!   the package's platform: the host rejects packages built for another target.
//! * `plugin/plugin.so`: the native library (the Windows pipeline's `plugin/plugin.dll`). The
//!   Linux host requires this canonical entry name.
//! * `lua/main.lua` for `lua-*` packages.
//!
//! The archive is the strict canonical subset the host importer accepts: store-only, UTF-8 names,
//! no extra fields or data descriptors, entries in manifest order, central directory right after
//! the last entry.

use std::{
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

const ROOT_MODULE_CONTRACT_NAMESPACE_V1: u32 = 0x5345_0001;
const ROOT_MODULE_CONTRACT_VALUE_V1: u32 = 1;
/// `explorer_extension_api::ABI_SCHEMA_V1.revision()`.
const ABI_SCHEMA_REVISION: u16 = 2;
/// Canonical archive entry of the native library on Linux hosts.
const NATIVE_PAYLOAD: &str = "plugin/plugin.so";
const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;

struct Options {
    project: PathBuf,
    library: PathBuf,
    output: PathBuf,
    bundle_id: Option<String>,
    target: String,
}

fn main() -> ExitCode {
    match parse_options().and_then(|options| run(&options)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("linux-sepack: {error}");
            ExitCode::FAILURE
        }
    }
}

fn parse_options() -> Result<Options, String> {
    let mut project = None;
    let mut library = None;
    let mut output = None;
    let mut bundle_id = None;
    let mut target = default_target().to_owned();
    let mut arguments = std::env::args().skip(1);
    while let Some(flag) = arguments.next() {
        let mut value = || {
            arguments
                .next()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match flag.as_str() {
            "--project" => project = Some(PathBuf::from(value()?)),
            "--library" => library = Some(PathBuf::from(value()?)),
            "--output" => output = Some(PathBuf::from(value()?)),
            "--bundle-id" => bundle_id = Some(value()?),
            "--target" => target = value()?,
            "-h" | "--help" => {
                return Err(
                    "usage: --project DIR --library LIB.so --output OUT.sepack [--bundle-id ID] [--target TRIPLE]"
                        .into(),
                );
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(Options {
        project: project.ok_or("--project is required")?,
        library: library.ok_or("--library is required")?,
        output: output.ok_or("--output is required")?,
        bundle_id,
        target,
    })
}

const fn default_target() -> &'static str {
    if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    }
}

fn run(options: &Options) -> Result<(), String> {
    let project_text = read_text(&options.project.join("plugin-project.json"))?;
    let bundle_id = match &options.bundle_id {
        Some(id) => id.clone(),
        None => sdk_bundle_id(&options.project)?,
    };
    let project = parse_project(&project_text, &bundle_id)?;
    let id = string_at(&project, "/package/id")?;
    let mut payloads = vec![(
        NATIVE_PAYLOAD.to_owned(),
        "rust_dll",
        read_bytes(&options.library)?,
    )];
    if !is_elf(&payloads[0].2) {
        return Err(format!(
            "{} is not an ELF shared object",
            options.library.display()
        ));
    }
    let is_lua = id.starts_with("lua-");
    if is_lua {
        payloads.push((
            "lua/main.lua".to_owned(),
            "lua_script",
            read_bytes(&options.project.join("lua/main.lua"))?,
        ));
    }
    let manifest = package_manifest(&project, &options.target, &payloads, is_lua)?;
    let manifest_bytes = serde_json::to_vec(&manifest).map_err(|error| error.to_string())?;
    let mut entries = vec![("manifest.json".to_owned(), manifest_bytes)];
    entries.extend(payloads.into_iter().map(|(path, _, bytes)| (path, bytes)));
    let archive = canonical_store_zip(&entries)?;
    if let Some(parent) = options.output.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let temporary = options.output.with_extension("sepack.partial");
    fs::write(&temporary, &archive).map_err(|error| format!("{}: {error}", temporary.display()))?;
    fs::rename(&temporary, &options.output)
        .map_err(|error| format!("{}: {error}", options.output.display()))?;
    println!("{} ({} bytes)", options.output.display(), archive.len());
    Ok(())
}

/// `sdk/sdk-lock.json` next to the fixture tree (`<sdk>/fixtures/<plugin>`), when present.
fn sdk_bundle_id(project: &Path) -> Result<String, String> {
    let lock = project
        .ancestors()
        .map(|ancestor| ancestor.join("sdk-lock.json"))
        .find(|candidate| candidate.is_file())
        .ok_or("no sdk-lock.json above the project; pass --bundle-id")?;
    let value: Value = serde_json::from_str(&read_text(&lock)?)
        .map_err(|error| format!("{}: {error}", lock.display()))?;
    string_at(&value, "/bundle_id")
}

/// `plugin-project.json` templates carry unquoted `@ABI_SCHEMA@`-style placeholders that the
/// Windows build materializes; substitute them before parsing.
fn parse_project(text: &str, bundle_id: &str) -> Result<Value, String> {
    let text = text
        .replace("@SDK_BUNDLE_ID@", bundle_id)
        .replace("@ABI_SCHEMA@", &ABI_SCHEMA_REVISION.to_string())
        .replace("@SOURCE_SIZE@", "0")
        .replace("@SOURCE_SHA256@", &"0".repeat(64));
    serde_json::from_str(&text).map_err(|error| format!("plugin-project.json: {error}"))
}

fn package_manifest(
    project: &Value,
    target: &str,
    payloads: &[(String, &str, Vec<u8>)],
    is_lua: bool,
) -> Result<Value, String> {
    let id = string_at(project, "/package/id")?;
    let contacts = project
        .pointer("/publisher/contacts")
        .and_then(Value::as_array)
        .ok_or("publisher.contacts is missing")?
        .iter()
        .map(|contact| {
            let kind = contact["kind"].as_str().unwrap_or_default();
            let value = contact["value"].as_str().unwrap_or_default();
            if !matches!(kind, "support" | "security") || !value.contains('@') {
                return Err(format!(
                    "publisher contact {value:?} must be a support/security email"
                ));
            }
            Ok(json!({ "kind": "email", "value": value, "purposes": [kind] }))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let features = project
        .pointer("/features")
        .and_then(Value::as_array)
        .ok_or("features is missing")?
        .iter()
        .map(|feature| {
            json!({ "id": feature["id"], "capabilities": feature["capabilities"], "dependencies": [] })
        })
        .collect::<Vec<_>>();
    let payloads = payloads
        .iter()
        .map(|(path, kind, bytes)| {
            json!({
                "path": path,
                "size": bytes.len(),
                "sha256": hex(&Sha256::digest(bytes)),
                "kind": kind,
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "manifest_version": 1,
        "package": { "id": id, "version": string_at(project, "/package/version")? },
        "publisher": {
            "id": string_at(project, "/publisher/id")?,
            "display_name": string_at(project, "/publisher/display_name")?,
            "contacts": contacts,
        },
        "sdk": {
            "bundle_id": string_at(project, "/sdk/bundle_id")?,
            "target": target,
            "abi_schema": project.pointer("/sdk/abi_schema").cloned().unwrap_or(json!(ABI_SCHEMA_REVISION)),
            "gpui": project.pointer("/sdk/gpui").cloned().unwrap_or(json!(false)),
            "ui_abi_fingerprint": project.pointer("/sdk/ui_abi_fingerprint").cloned().unwrap_or(Value::Null),
        },
        "rust": [{
            "id": string_at(project, "/rust/crate_name")?,
            "entrypoint": NATIVE_PAYLOAD,
            "root_contract_id": {
                "namespace": ROOT_MODULE_CONTRACT_NAMESPACE_V1,
                "value": ROOT_MODULE_CONTRACT_VALUE_V1,
            },
            "sdk_major": 1,
        }],
        "lua": if is_lua { json!([{ "id": id, "entrypoint": "lua/main.lua" }]) } else { json!([]) },
        "skins": [],
        "locales": [],
        "tools": [],
        "features": features,
        "dependencies": [],
        "payloads": payloads,
        "signature": { "kind": "unsigned" },
        "data_version": 1,
    }))
}

fn canonical_store_zip(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    const LOCAL: u32 = 0x0403_4b50;
    const CENTRAL: u32 = 0x0201_4b50;
    const END: u32 = 0x0605_4b50;
    const UTF8: u16 = 0x0800;
    let mut archive = Vec::new();
    let mut central = Vec::new();
    for (name, content) in entries {
        let offset = u32::try_from(archive.len()).map_err(|_| "archive exceeds 4 GiB")?;
        let crc = crc32(content);
        let length = u32::try_from(content.len()).map_err(|_| "entry exceeds 4 GiB")?;
        let name_length = u16::try_from(name.len()).map_err(|_| "entry name too long")?;
        for (buffer, central_record) in [(&mut archive, false), (&mut central, true)] {
            buffer.extend_from_slice(&if central_record { CENTRAL } else { LOCAL }.to_le_bytes());
            if central_record {
                buffer.extend_from_slice(&((3_u16 << 8) | 20).to_le_bytes());
            }
            buffer.extend_from_slice(&20_u16.to_le_bytes());
            buffer.extend_from_slice(&UTF8.to_le_bytes());
            buffer.extend_from_slice(&[0; 6]); // method store, mod time, mod date
            buffer.extend_from_slice(&crc.to_le_bytes());
            buffer.extend_from_slice(&length.to_le_bytes());
            buffer.extend_from_slice(&length.to_le_bytes());
            buffer.extend_from_slice(&name_length.to_le_bytes());
            buffer.extend_from_slice(&0_u16.to_le_bytes()); // extra length
            if central_record {
                buffer.extend_from_slice(&[0; 6]); // comment, disk, internal attributes
                buffer.extend_from_slice(&(0o100_644_u32 << 16).to_le_bytes());
                buffer.extend_from_slice(&offset.to_le_bytes());
            }
            buffer.extend_from_slice(name.as_bytes());
            if !central_record {
                buffer.extend_from_slice(content);
            }
        }
    }
    let central_offset = u32::try_from(archive.len()).map_err(|_| "archive exceeds 4 GiB")?;
    let central_size = u32::try_from(central.len()).map_err(|_| "central directory too large")?;
    let count = u16::try_from(entries.len()).map_err(|_| "too many entries")?;
    archive.extend_from_slice(&central);
    archive.extend_from_slice(&END.to_le_bytes());
    archive.extend_from_slice(&[0; 4]); // disk numbers
    archive.extend_from_slice(&count.to_le_bytes());
    archive.extend_from_slice(&count.to_le_bytes());
    archive.extend_from_slice(&central_size.to_le_bytes());
    archive.extend_from_slice(&central_offset.to_le_bytes());
    archive.extend_from_slice(&0_u16.to_le_bytes());
    Ok(archive)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0_u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

fn is_elf(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x7fELF")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn string_at(value: &Value, pointer: &str) -> Result<String, String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("plugin-project.json is missing {pointer}"))
}

fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !metadata.is_file() || metadata.len() > MAX_INPUT_BYTES {
        return Err(format!(
            "{} must be a regular file under 256 MiB",
            path.display()
        ));
    }
    fs::read(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn read_text(path: &Path) -> Result<String, String> {
    String::from_utf8(read_bytes(path)?).map_err(|_| format!("{} is not UTF-8", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_reference_vector() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn template_placeholders_are_materialized() {
        let project = parse_project(
            r#"{"package":{"id":"x"},"sdk":{"bundle_id":"@SDK_BUNDLE_ID@","abi_schema":@ABI_SCHEMA@}}"#,
            "sdk-1",
        )
        .unwrap();
        assert_eq!(project["sdk"]["bundle_id"], "sdk-1");
        assert_eq!(project["sdk"]["abi_schema"], 2);
    }

    #[test]
    fn archive_layout_is_contiguous_store_only() {
        let archive = canonical_store_zip(&[
            ("manifest.json".into(), b"{}".to_vec()),
            (NATIVE_PAYLOAD.into(), b"\x7fELF".to_vec()),
        ])
        .unwrap();
        // Local header 30 + name + data for each entry, then the central directory.
        let first = 30 + "manifest.json".len() + 2;
        let second = 30 + NATIVE_PAYLOAD.len() + 4;
        assert_eq!(
            &archive[first + second..first + second + 4],
            &0x0201_4b50_u32.to_le_bytes()
        );
        assert_eq!(&archive[8..10], &[0, 0], "method is store");
        assert_eq!(
            &archive[archive.len() - 22..archive.len() - 18],
            &0x0605_4b50_u32.to_le_bytes()
        );
    }
}
