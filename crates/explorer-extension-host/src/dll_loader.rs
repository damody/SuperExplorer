//! Per-DLL, pre-callback loading for sealed Rust extension packages.
//!
//! This module deliberately does not own package startup, registrar dispatch,
//! draining, or unloading. `abi_stable` root values contain pointers into their
//! DLLs, so each mapped library is retained for the process lifetime before any
//! root reference can escape this module.

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    fmt,
    marker::PhantomData,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

use abi_stable::{
    library::{AbiHeaderRef, LibraryError, ROOT_MODULE_LOADER_NAME_WITH_NUL, RootModule},
    std_types::ROption,
};
use explorer_extension_api::{
    AbiErrorCodeV1, AbiErrorV1, BatchColumnContextV1, BatchColumnProviderObjectV1,
    CellRenderContextV1, CellRenderPlanV1, ExtensionRootModuleV1_Ref, FolderSizeMeasureRequestV1,
    FolderSizeMeasureResultV1, PluginMetadataV1, ROOT_MODULE_CONTRACT_ID_V1,
    RegisteredContributionKindV1, RegistrarOutputV1, RegistrationStatusV1, SDK_MAJOR_VERSION_V1,
    SizeMapRenderContextV1, SizeMapRenderPlanV1, SizeMapViewObjectV1, UiAbiFingerprintV1,
    VirtualEnumerateRequestV1, VirtualEnumerationOutcomeV1, VirtualFolderProviderObjectV1,
    VirtualMutationOutcomeV1, VirtualMutationRequestV1, VirtualReadOutcomeV1, VirtualReadRequestV1,
    VisualColumnObjectV1, registrar_request_v1,
};
use serde::Deserialize;
use thiserror::Error;

use crate::{
    BatchColumnRuntimeRequestV1, ExtensionHost, ExtensionJobAuthorityV1,
    ExtensionJobRuntimeErrorV1, ExtensionJobRuntimeV1, HostBatchColumnItemV1,
    HostRegistrationErrorV1, PackageManifestErrorV1, PackageManifestV1, PackageValidationErrorV1,
    PreparedBatchColumnDispatchTicketV1, ResolvedPackageV1, SealedPackageActivationGuardV1,
    SinglePluginBatchColumnCallErrorV1, SinglePluginContributionSummaryV1, SinglePluginLoadErrorV1,
    SinglePluginLoadSummaryV1, SinglePluginSizeMapViewCallErrorV1,
    SinglePluginVirtualFolderCallErrorV1, SinglePluginVisualColumnCallErrorV1,
    package_validation::sealed_manifest_canonical_digest,
    plugin_call_guard::{self, NativeCallOperationV1, PluginCallGuardStoreV1, PluginCallGuardV1},
    runtime_authority::{
        AuthorityAdapterV1, AuthorityClaimsV1, AuthorityEnvelopeV1, RuntimeAuthorityV1,
    },
};

const MANIFEST_ABI_SCHEMA_V1: u32 = 2;
const ROOT_MODULE_CONTRACT_LABEL_V1: &str = "root-contract-v1";
const HOST_UI_ABI_FINGERPRINT_ARTIFACT: &str = include_str!("../../../sdk/ui-abi-fingerprint.json");
static HOST_UI_ABI_FINGERPRINT: OnceLock<Result<HostUiAbiFingerprintV1, ()>> = OnceLock::new();
static RESIDENT_LOAD_STATE: OnceLock<Mutex<ResidentLoadStateV1>> = OnceLock::new();

/// Loads every declared Rust DLL for one resolved package without invoking a
/// plugin registrar.
///
/// The host UI fingerprint is build-time authority from the approved SDK
/// artifact, never caller-supplied package data. Only the private native
/// lifecycle consumes the returned roots; no raw registrar bypass is exposed.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ExtensionDllLoaderV1;

impl ExtensionDllLoaderV1 {
    /// Validates and maps all Rust roots declared by `resolved` atomically from
    /// the caller's perspective.
    ///
    /// Manifest compatibility is preflighted for the entire package before any
    /// DLL is mapped. If a later per-DLL layout or semantic check fails, no root
    /// is returned and no registrar callback has been invoked.
    ///
    /// # Errors
    ///
    /// Returns a typed error for a manifest preflight, sealed activation,
    /// Windows loading, `abi_stable` layout, or root semantic failure.
    #[allow(
        clippy::trivially_copy_pass_by_ref,
        clippy::unused_self,
        reason = "keeps the public loader surface ready for future host-owned configuration"
    )]
    pub(crate) fn load_package(
        &self,
        resolved: &ResolvedPackageV1<'_>,
    ) -> Result<LoadedPackageRootsV1, ExtensionDllLoadErrorV1> {
        let manifest = resolved.manifest();
        Self::preflight_manifest(manifest)?;
        let sealed_manifest_digest =
            sealed_manifest_canonical_digest(manifest).map_err(|source| {
                ExtensionDllLoadErrorV1::CanonicalManifestDigest {
                    package_id: manifest.package.id.clone(),
                    source,
                }
            })?;
        if let Some(loaded) = Self::resident_cached_load(&sealed_manifest_digest)? {
            return Ok(loaded);
        }
        if manifest.rust.is_empty() {
            return Ok(LoadedPackageRootsV1::bound_to(
                resolved,
                sealed_manifest_digest,
                Vec::new(),
            ));
        }

        let activation_guard = match resolved.validation_result().activation_guard() {
            Ok(guard) => guard,
            Err(source) => {
                if let Some(loaded) = Self::reject_after_guard_failure(&sealed_manifest_digest)? {
                    return Ok(loaded);
                }
                return Err(ExtensionDllLoadErrorV1::ActivationGuard(source));
            }
        };
        if let Some(loaded) = Self::begin_resident_load(&sealed_manifest_digest)? {
            return Ok(loaded);
        }
        // The guard holds sealed file and directory leases. Keep it process-resident
        // before mapping any DLL so a failed later map cannot reopen a mutation
        // window or close a mapped image's backing file.
        let activation_guard = Box::leak(Box::new(activation_guard));

        let result = Self::map_package_roots(manifest, activation_guard);
        match result {
            Ok(roots) => {
                let loaded =
                    LoadedPackageRootsV1::bound_to(resolved, sealed_manifest_digest.clone(), roots);
                Self::finish_resident_load(&sealed_manifest_digest, loaded.clone())?;
                Ok(loaded)
            }
            Err(error) => {
                Self::reject_resident_load(&sealed_manifest_digest)?;
                Err(error)
            }
        }
    }

    fn map_package_roots(
        manifest: &PackageManifestV1,
        activation_guard: &SealedPackageActivationGuardV1,
    ) -> Result<Vec<LoadedExtensionRootV1>, ExtensionDllLoadErrorV1> {
        let mut roots = Vec::with_capacity(manifest.rust.len());
        let mut entries = manifest.rust.iter().collect::<Vec<_>>();
        entries.sort_by(|left, right| left.id.cmp(&right.id));
        for entry in entries {
            let payload = manifest
                .payloads
                .iter()
                .find(|payload| {
                    payload.path.eq_ignore_ascii_case(&entry.entrypoint)
                        && matches!(payload.kind, crate::PayloadKindV1::RustDll)
                })
                .ok_or_else(|| ExtensionDllLoadErrorV1::SealedPayloadUnavailable {
                    entrypoint_id: entry.id.clone(),
                    entrypoint: entry.entrypoint.clone(),
                })?;

            if activation_guard.payload_file(&payload.path).is_none() {
                return Err(ExtensionDllLoadErrorV1::SealedPayloadUnavailable {
                    entrypoint_id: entry.id.clone(),
                    entrypoint: payload.path.clone(),
                });
            }

            let root = load_root_from_path(
                &activation_guard.package_root().join(&payload.path),
                &entry.id,
            )?;
            let metadata = ExtensionHost::new().validate_root(root).map_err(|error| {
                ExtensionDllLoadErrorV1::RootValidation {
                    entrypoint_id: entry.id.clone(),
                    error,
                }
            })?;
            Self::validate_binary_ui_fingerprint(manifest, entry.id.as_str(), root)?;
            roots.push(LoadedExtensionRootV1 {
                entrypoint_id: entry.id.clone(),
                root_contract_id: ROOT_MODULE_CONTRACT_LABEL_V1,
                entrypoint_path: payload.path.clone(),
                metadata,
                root,
            });
        }

        Ok(roots)
    }

    fn preflight_manifest(manifest: &PackageManifestV1) -> Result<(), ExtensionDllLoadErrorV1> {
        if manifest.sdk.abi_schema != MANIFEST_ABI_SCHEMA_V1 {
            return Err(ExtensionDllLoadErrorV1::ManifestAbiSchemaMismatch {
                package_id: manifest.package.id.clone(),
                actual: manifest.sdk.abi_schema,
                expected: MANIFEST_ABI_SCHEMA_V1,
            });
        }

        let mut entrypoint_paths = BTreeSet::new();
        for entry in &manifest.rust {
            if entry.sdk_major != SDK_MAJOR_VERSION_V1 {
                return Err(ExtensionDllLoadErrorV1::EntrypointSdkMajorMismatch {
                    package_id: manifest.package.id.clone(),
                    entrypoint_id: entry.id.clone(),
                    actual: entry.sdk_major,
                    expected: SDK_MAJOR_VERSION_V1,
                });
            }
            if !entrypoint_paths.insert(entry.entrypoint.to_ascii_lowercase()) {
                return Err(ExtensionDllLoadErrorV1::DuplicateRustEntrypointPath {
                    package_id: manifest.package.id.clone(),
                    entrypoint: entry.entrypoint.clone(),
                });
            }
            if entry.root_contract_id.namespace != ROOT_MODULE_CONTRACT_ID_V1.namespace.into_raw()
                || entry.root_contract_id.value != ROOT_MODULE_CONTRACT_ID_V1.value
            {
                return Err(ExtensionDllLoadErrorV1::RootContractMismatch {
                    package_id: manifest.package.id.clone(),
                    entrypoint_id: entry.id.clone(),
                    actual_namespace: entry.root_contract_id.namespace,
                    actual_value: entry.root_contract_id.value,
                });
            }
            if !manifest.payloads.iter().any(|payload| {
                payload.path.eq_ignore_ascii_case(&entry.entrypoint)
                    && matches!(payload.kind, crate::PayloadKindV1::RustDll)
            }) {
                return Err(ExtensionDllLoadErrorV1::SealedPayloadUnavailable {
                    entrypoint_id: entry.id.clone(),
                    entrypoint: entry.entrypoint.clone(),
                });
            }
        }

        if manifest.sdk.gpui {
            let expected = host_ui_abi_fingerprint()?;
            let actual = manifest.sdk.ui_abi_fingerprint.as_deref().ok_or_else(|| {
                ExtensionDllLoadErrorV1::ManifestGpuiFingerprintMissing {
                    package_id: manifest.package.id.clone(),
                }
            })?;
            if actual != expected.fingerprint {
                return Err(ExtensionDllLoadErrorV1::GpuiFingerprintMismatch {
                    host_bundle_id: expected.bundle_id.clone(),
                    host_fingerprint: expected.fingerprint.clone(),
                    plugin_bundle_id: manifest.sdk.bundle_id.clone(),
                    plugin_fingerprint: actual.to_owned(),
                });
            }
        }

        Ok(())
    }

    fn validate_binary_ui_fingerprint(
        manifest: &PackageManifestV1,
        entrypoint_id: &str,
        root: ExtensionRootModuleV1_Ref,
    ) -> Result<(), ExtensionDllLoadErrorV1> {
        let binary_fingerprint = Some(root.ui_abi_fingerprint_sha256());
        if !manifest.sdk.gpui {
            if matches!(binary_fingerprint, Some(ROption::RSome(_))) {
                return Err(ExtensionDllLoadErrorV1::UnexpectedBinaryUiFingerprint {
                    entrypoint_id: entrypoint_id.to_owned(),
                });
            }
            return Ok(());
        }

        let Some(ROption::RSome(binary_fingerprint)) = binary_fingerprint else {
            return Err(ExtensionDllLoadErrorV1::MissingBinaryUiFingerprint {
                entrypoint_id: entrypoint_id.to_owned(),
            });
        };
        let host = host_ui_abi_fingerprint()?;
        let manifest_fingerprint = manifest.sdk.ui_abi_fingerprint.as_deref().ok_or_else(|| {
            ExtensionDllLoadErrorV1::ManifestGpuiFingerprintMissing {
                package_id: manifest.package.id.clone(),
            }
        })?;
        let manifest_bytes = UiAbiFingerprintV1::from_lower_hex(manifest_fingerprint).ok_or(
            ExtensionDllLoadErrorV1::ManifestGpuiFingerprintMissing {
                package_id: manifest.package.id.clone(),
            },
        )?;
        if binary_fingerprint != manifest_bytes || binary_fingerprint.bytes() != host.bytes {
            return Err(ExtensionDllLoadErrorV1::BinaryUiFingerprintMismatch {
                entrypoint_id: entrypoint_id.to_owned(),
                host_bundle_id: host.bundle_id.clone(),
                host_fingerprint: host.fingerprint.clone(),
                plugin_bundle_id: manifest.sdk.bundle_id.clone(),
                manifest_fingerprint: manifest_fingerprint.to_owned(),
            });
        }
        Ok(())
    }

    fn resident_cached_load(
        digest: &str,
    ) -> Result<Option<LoadedPackageRootsV1>, ExtensionDllLoadErrorV1> {
        let state = resident_load_state()?;
        match state.entries.get(digest) {
            Some(ResidentLoadEntryV1::Loaded(loaded)) => Ok(Some(loaded.clone())),
            Some(ResidentLoadEntryV1::Attempting) => {
                Err(ExtensionDllLoadErrorV1::AlreadyAttempted {
                    sealed_manifest_digest: digest.to_owned(),
                })
            }
            Some(ResidentLoadEntryV1::Rejected) => {
                Err(ExtensionDllLoadErrorV1::PreviouslyRejected {
                    sealed_manifest_digest: digest.to_owned(),
                })
            }
            None => Ok(None),
        }
    }

    fn begin_resident_load(
        digest: &str,
    ) -> Result<Option<LoadedPackageRootsV1>, ExtensionDllLoadErrorV1> {
        let mut state = resident_load_state()?;
        match state.entries.get(digest) {
            Some(ResidentLoadEntryV1::Loaded(loaded)) => return Ok(Some(loaded.clone())),
            Some(ResidentLoadEntryV1::Attempting) => {
                return Err(ExtensionDllLoadErrorV1::AlreadyAttempted {
                    sealed_manifest_digest: digest.to_owned(),
                });
            }
            Some(ResidentLoadEntryV1::Rejected) => {
                return Err(ExtensionDllLoadErrorV1::PreviouslyRejected {
                    sealed_manifest_digest: digest.to_owned(),
                });
            }
            None => {}
        }
        state
            .entries
            .insert(digest.to_owned(), ResidentLoadEntryV1::Attempting);
        Ok(None)
    }

    fn reject_after_guard_failure(
        digest: &str,
    ) -> Result<Option<LoadedPackageRootsV1>, ExtensionDllLoadErrorV1> {
        let mut state = resident_load_state()?;
        match state.entries.get(digest) {
            Some(ResidentLoadEntryV1::Loaded(loaded)) => Ok(Some(loaded.clone())),
            Some(ResidentLoadEntryV1::Attempting) => {
                Err(ExtensionDllLoadErrorV1::AlreadyAttempted {
                    sealed_manifest_digest: digest.to_owned(),
                })
            }
            Some(ResidentLoadEntryV1::Rejected) => {
                Err(ExtensionDllLoadErrorV1::PreviouslyRejected {
                    sealed_manifest_digest: digest.to_owned(),
                })
            }
            None => {
                state
                    .entries
                    .insert(digest.to_owned(), ResidentLoadEntryV1::Rejected);
                Ok(None)
            }
        }
    }

    fn finish_resident_load(
        digest: &str,
        loaded: LoadedPackageRootsV1,
    ) -> Result<(), ExtensionDllLoadErrorV1> {
        let mut state = resident_load_state()?;
        state
            .entries
            .insert(digest.to_owned(), ResidentLoadEntryV1::Loaded(loaded));
        Ok(())
    }

    fn reject_resident_load(digest: &str) -> Result<(), ExtensionDllLoadErrorV1> {
        let mut state = resident_load_state()?;
        state
            .entries
            .insert(digest.to_owned(), ResidentLoadEntryV1::Rejected);
        Ok(())
    }
}

/// Loads one explicitly supplied development DLL through the production
/// `abi_stable` root and SDK registrar path.
///
/// This intentionally has no package discovery, manifest, lifecycle, or
/// multi-plugin behavior. The returned value contains copied data only; the
/// mapped DLL and its ABI objects remain private and process-resident.
pub(crate) fn load_single_plugin_dll(
    path: &Path,
    markers: Arc<PluginCallGuardStoreV1>,
) -> Result<SinglePluginLoadSummaryV1, SinglePluginLoadErrorV1> {
    load_single_plugin_visual_column_runtime(path, markers).map(|runtime| runtime.into_summary())
}

/// Direct-loader runtime retaining the ABI-safe objects registered by one DLL.
///
/// This is intentionally a single-owner object.  It is `Send` so the measure
/// instance can be moved into a background worker; callers load a distinct
/// runtime for the GPUI-thread renderer rather than sharing or concurrently
/// re-entering one object.
pub struct SinglePluginVisualColumnRuntimeV1 {
    summary: SinglePluginLoadSummaryV1,
    measure_columns: BTreeMap<String, VisualColumnObjectV1>,
    render_columns: BTreeMap<String, VisualColumnObjectV1>,
    size_map_views: BTreeMap<String, SizeMapViewObjectV1>,
    batch_column_providers: BTreeMap<String, BatchColumnProviderObjectV1>,
    batch_folder_admission: BTreeMap<String, explorer_extension_api::FolderAdmissionPolicyV1>,
    virtual_folder_providers: BTreeMap<String, VirtualFolderProviderObjectV1>,
    batch_lock_owner_capabilities: BTreeSet<String>,
    renderer_authority: Arc<RuntimeAuthorityV1>,
    renderer_grants: BTreeMap<String, AuthorityEnvelopeV1>,
    direct_call_guard: DirectPluginCallGuardV1,
}

/// Durable marker identity for direct development-DLL callbacks. The direct
/// one-plugin path has no package manifest, so it derives the stable marker
/// identity solely from already validated root metadata.
#[derive(Clone)]
struct DirectPluginCallGuardV1 {
    markers: Arc<PluginCallGuardStoreV1>,
    package_id: String,
    digest: String,
    namespace: u32,
    value: u64,
}

impl DirectPluginCallGuardV1 {
    fn from_metadata(metadata: PluginMetadataV1, markers: Arc<PluginCallGuardStoreV1>) -> Self {
        let plugin = metadata.plugin_id;
        let primary = metadata.primary_interface_id;
        Self {
            markers,
            package_id: format!(
                "direct-{:08x}-{:016x}",
                plugin.namespace.into_raw(),
                plugin.value
            ),
            // The marker format requires a 64-hex digest.  Direct DLLs have
            // no sealed manifest, so bind it deterministically to the two
            // root identities that validation has already accepted.
            digest: format!(
                "{:08x}{:016x}{:08x}{:016x}{:016x}",
                plugin.namespace.into_raw(),
                plugin.value,
                primary.namespace.into_raw(),
                primary.value,
                0_u64,
            ),
            namespace: primary.namespace.into_raw(),
            value: primary.value,
        }
    }

    fn marker(
        &self,
        callback_id: &str,
        operation: NativeCallOperationV1,
    ) -> plugin_call_guard::MarkerV1 {
        plugin_call_guard::marker_with_operation(
            &self.package_id,
            &self.digest,
            callback_id,
            ROOT_MODULE_CONTRACT_LABEL_V1,
            self.namespace,
            self.value,
            operation,
        )
    }

    fn begin(
        &self,
        callback_id: &str,
        operation: NativeCallOperationV1,
    ) -> Result<PluginCallGuardV1, ()> {
        self.markers
            .begin(&self.marker(callback_id, operation))
            .map_err(|_| ())
    }

    fn denies_any_direct_callback(&self) -> bool {
        [
            ("direct-registrar", NativeCallOperationV1::Registrar),
            ("direct-batch", NativeCallOperationV1::BatchColumnProvider),
            ("direct-measure", NativeCallOperationV1::VisualMeasure),
            ("direct-render", NativeCallOperationV1::VisualRender),
            ("direct-size-map", NativeCallOperationV1::VisualRender),
        ]
        .into_iter()
        .any(|(callback, operation)| self.markers.denies(&self.marker(callback, operation)))
    }
}

/// Background-worker owner for retained folder-size measure objects.
pub struct SinglePluginVisualMeasureRuntimeV1 {
    columns: BTreeMap<String, VisualColumnObjectV1>,
    direct_call_guard: DirectPluginCallGuardV1,
    // Retained ABI objects are intentionally single-worker owned even though
    // their generated trait vtables are Send + Sync.
    _single_owner: PhantomData<Cell<()>>,
}

/// Bounded-worker owner for retained data-only visual renderer objects.
pub struct SinglePluginVisualRenderRuntimeV1 {
    columns: BTreeMap<String, VisualColumnObjectV1>,
    direct_call_guard: DirectPluginCallGuardV1,
    runtime_authority: Arc<RuntimeAuthorityV1>,
    grants: BTreeMap<String, AuthorityEnvelopeV1>,
    owner_thread: Option<std::thread::ThreadId>,
    _single_owner: PhantomData<Cell<()>>,
}

/// Bounded-worker owner for retained data-only Size Map renderer objects.
pub struct SinglePluginSizeMapViewRuntimeV1 {
    views: BTreeMap<String, SizeMapViewObjectV1>,
    direct_call_guard: DirectPluginCallGuardV1,
    runtime_authority: Arc<RuntimeAuthorityV1>,
    grants: BTreeMap<String, AuthorityEnvelopeV1>,
    owner_thread: Option<std::thread::ThreadId>,
    _single_owner: PhantomData<Cell<()>>,
}

/// Background-worker owner for retained bounded batch-column providers.
///
/// The provider's ABI adapter rejects concurrent re-entry; the wrapper keeps
/// the direct single-plugin loader's same one-worker ownership rule.
pub struct SinglePluginBatchColumnRuntimeV1 {
    plugin_id: explorer_extension_api::StableIdV1,
    providers: BTreeMap<String, BatchColumnProviderObjectV1>,
    folder_admission: BTreeMap<String, explorer_extension_api::FolderAdmissionPolicyV1>,
    lock_owner_capabilities: BTreeSet<String>,
    direct_call_guard: DirectPluginCallGuardV1,
    _single_owner: PhantomData<Cell<()>>,
}

/// Background-worker owner for retained bounded virtual-folder providers.
pub struct SinglePluginVirtualFolderRuntimeV1 {
    providers: BTreeMap<String, VirtualFolderProviderObjectV1>,
    direct_call_guard: DirectPluginCallGuardV1,
    _single_owner: PhantomData<Cell<()>>,
}

impl SinglePluginVisualColumnRuntimeV1 {
    #[must_use]
    pub fn summary(&self) -> &SinglePluginLoadSummaryV1 {
        &self.summary
    }

    #[must_use]
    pub fn into_summary(self) -> SinglePluginLoadSummaryV1 {
        self.summary
    }

    /// Separates the single direct loader result into independently movable,
    /// single-owner background measure and GPUI-thread render runtimes.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        SinglePluginLoadSummaryV1,
        SinglePluginVisualMeasureRuntimeV1,
        SinglePluginVisualRenderRuntimeV1,
    ) {
        (
            self.summary,
            SinglePluginVisualMeasureRuntimeV1 {
                columns: self.measure_columns,
                direct_call_guard: self.direct_call_guard.clone(),
                _single_owner: PhantomData,
            },
            SinglePluginVisualRenderRuntimeV1 {
                columns: self.render_columns,
                direct_call_guard: self.direct_call_guard,
                runtime_authority: self.renderer_authority,
                grants: self.renderer_grants,
                owner_thread: None,
                _single_owner: PhantomData,
            },
        )
    }

    /// Separates the unified direct-loader result into the existing folder-size
    /// runtimes plus an optional Size Map GPUI-thread renderer runtime.
    ///
    /// A direct DLL can supply either example. Empty maps are valid so the
    /// existing folder-size startup path never requires a Size Map object.
    #[must_use]
    pub fn into_parts_with_size_map(
        self,
    ) -> (
        SinglePluginLoadSummaryV1,
        SinglePluginVisualMeasureRuntimeV1,
        SinglePluginVisualRenderRuntimeV1,
        SinglePluginSizeMapViewRuntimeV1,
    ) {
        (
            self.summary,
            SinglePluginVisualMeasureRuntimeV1 {
                columns: self.measure_columns,
                direct_call_guard: self.direct_call_guard.clone(),
                _single_owner: PhantomData,
            },
            SinglePluginVisualRenderRuntimeV1 {
                columns: self.render_columns,
                direct_call_guard: self.direct_call_guard.clone(),
                runtime_authority: Arc::clone(&self.renderer_authority),
                grants: self.renderer_grants.clone(),
                owner_thread: None,
                _single_owner: PhantomData,
            },
            SinglePluginSizeMapViewRuntimeV1 {
                views: self.size_map_views,
                direct_call_guard: self.direct_call_guard,
                runtime_authority: self.renderer_authority,
                grants: self.renderer_grants,
                owner_thread: None,
                _single_owner: PhantomData,
            },
        )
    }

    /// Separates all retained direct-loader objects, including the bounded
    /// batch-column provider used by the Rust tokei example.
    #[must_use]
    pub fn into_parts_with_batch_columns(
        self,
    ) -> (
        SinglePluginLoadSummaryV1,
        SinglePluginVisualMeasureRuntimeV1,
        SinglePluginVisualRenderRuntimeV1,
        SinglePluginSizeMapViewRuntimeV1,
        SinglePluginBatchColumnRuntimeV1,
    ) {
        let plugin_id = self.summary.plugin_id;
        (
            self.summary,
            SinglePluginVisualMeasureRuntimeV1 {
                columns: self.measure_columns,
                direct_call_guard: self.direct_call_guard.clone(),
                _single_owner: PhantomData,
            },
            SinglePluginVisualRenderRuntimeV1 {
                columns: self.render_columns,
                direct_call_guard: self.direct_call_guard.clone(),
                runtime_authority: Arc::clone(&self.renderer_authority),
                grants: self.renderer_grants.clone(),
                owner_thread: None,
                _single_owner: PhantomData,
            },
            SinglePluginSizeMapViewRuntimeV1 {
                views: self.size_map_views,
                direct_call_guard: self.direct_call_guard.clone(),
                runtime_authority: self.renderer_authority,
                grants: self.renderer_grants,
                owner_thread: None,
                _single_owner: PhantomData,
            },
            SinglePluginBatchColumnRuntimeV1 {
                plugin_id,
                providers: self.batch_column_providers,
                folder_admission: self.batch_folder_admission,
                lock_owner_capabilities: self.batch_lock_owner_capabilities,
                direct_call_guard: self.direct_call_guard,
                _single_owner: PhantomData,
            },
        )
    }

    /// Separates every direct-loader object, including virtual-folder providers.
    #[must_use]
    pub fn into_parts_with_virtual_folders(
        self,
    ) -> (
        SinglePluginLoadSummaryV1,
        SinglePluginVisualMeasureRuntimeV1,
        SinglePluginVisualRenderRuntimeV1,
        SinglePluginSizeMapViewRuntimeV1,
        SinglePluginBatchColumnRuntimeV1,
        SinglePluginVirtualFolderRuntimeV1,
    ) {
        let plugin_id = self.summary.plugin_id;
        (
            self.summary,
            SinglePluginVisualMeasureRuntimeV1 {
                columns: self.measure_columns,
                direct_call_guard: self.direct_call_guard.clone(),
                _single_owner: PhantomData,
            },
            SinglePluginVisualRenderRuntimeV1 {
                columns: self.render_columns,
                direct_call_guard: self.direct_call_guard.clone(),
                runtime_authority: Arc::clone(&self.renderer_authority),
                grants: self.renderer_grants.clone(),
                owner_thread: None,
                _single_owner: PhantomData,
            },
            SinglePluginSizeMapViewRuntimeV1 {
                views: self.size_map_views,
                direct_call_guard: self.direct_call_guard.clone(),
                runtime_authority: self.renderer_authority,
                grants: self.renderer_grants,
                owner_thread: None,
                _single_owner: PhantomData,
            },
            SinglePluginBatchColumnRuntimeV1 {
                plugin_id,
                providers: self.batch_column_providers,
                folder_admission: self.batch_folder_admission,
                lock_owner_capabilities: self.batch_lock_owner_capabilities,
                direct_call_guard: self.direct_call_guard.clone(),
                _single_owner: PhantomData,
            },
            SinglePluginVirtualFolderRuntimeV1 {
                providers: self.virtual_folder_providers,
                direct_call_guard: self.direct_call_guard,
                _single_owner: PhantomData,
            },
        )
    }
}

impl SinglePluginVirtualFolderRuntimeV1 {
    #[must_use]
    pub fn contains(&self, contribution_id: &str) -> bool {
        self.providers.contains_key(contribution_id)
    }

    pub fn enumerate(
        &self,
        contribution_id: &str,
        request: VirtualEnumerateRequestV1,
    ) -> Result<VirtualEnumerationOutcomeV1, SinglePluginVirtualFolderCallErrorV1> {
        let provider = self.providers.get(contribution_id).ok_or_else(|| {
            SinglePluginVirtualFolderCallErrorV1::MissingContribution(contribution_id.to_owned())
        })?;
        let permit = self
            .direct_call_guard
            .begin(
                "direct-virtual-folder",
                NativeCallOperationV1::VirtualFolderProvider,
            )
            .map_err(|_| SinglePluginVirtualFolderCallErrorV1::BlockedBySafeMode)?;
        let outcome = provider.enumerate(request);
        permit
            .clear()
            .map_err(|_| SinglePluginVirtualFolderCallErrorV1::MarkerClearFailed)?;
        Ok(outcome)
    }

    pub fn read(
        &self,
        contribution_id: &str,
        request: VirtualReadRequestV1,
    ) -> Result<VirtualReadOutcomeV1, SinglePluginVirtualFolderCallErrorV1> {
        let provider = self.providers.get(contribution_id).ok_or_else(|| {
            SinglePluginVirtualFolderCallErrorV1::MissingContribution(contribution_id.to_owned())
        })?;
        let permit = self
            .direct_call_guard
            .begin(
                "direct-virtual-folder",
                NativeCallOperationV1::VirtualFolderProvider,
            )
            .map_err(|_| SinglePluginVirtualFolderCallErrorV1::BlockedBySafeMode)?;
        let outcome = provider.read(request);
        permit
            .clear()
            .map_err(|_| SinglePluginVirtualFolderCallErrorV1::MarkerClearFailed)?;
        Ok(outcome)
    }

    pub fn mutate(
        &self,
        contribution_id: &str,
        request: VirtualMutationRequestV1,
    ) -> Result<VirtualMutationOutcomeV1, SinglePluginVirtualFolderCallErrorV1> {
        let provider = self.providers.get(contribution_id).ok_or_else(|| {
            SinglePluginVirtualFolderCallErrorV1::MissingContribution(contribution_id.to_owned())
        })?;
        let permit = self
            .direct_call_guard
            .begin(
                "direct-virtual-folder-mutation",
                NativeCallOperationV1::VirtualFolderProvider,
            )
            .map_err(|_| SinglePluginVirtualFolderCallErrorV1::BlockedBySafeMode)?;
        let outcome = provider.mutate(request);
        permit
            .clear()
            .map_err(|_| SinglePluginVirtualFolderCallErrorV1::MarkerClearFailed)?;
        Ok(outcome)
    }
}

impl SinglePluginBatchColumnRuntimeV1 {
    /// Returns the validated folder-admission policy registered for a batch
    /// column. Missing policies retain unlimited behavior.
    #[must_use]
    pub fn folder_admission_policy(
        &self,
        contribution_id: &str,
    ) -> Option<explorer_extension_api::FolderAdmissionPolicyV1> {
        self.folder_admission.get(contribution_id).copied()
    }

    /// Prepares the one explicit-DLL batch provider with a direct, bounded
    /// host authority. This is deliberately not package discovery: only a
    /// provider retained from the selected `--plugin-dll` can be dispatched.
    pub fn prepare_dispatch(
        &self,
        runtime: &ExtensionJobRuntimeV1,
        contribution_id: &str,
        job_generation: u64,
        item_generation: u64,
        location_generation: u64,
        source_generation: u64,
        items: Vec<HostBatchColumnItemV1>,
    ) -> Result<PreparedBatchColumnDispatchTicketV1, SinglePluginBatchColumnCallErrorV1> {
        self.prepare_dispatch_with_lock_owner_query(
            runtime,
            contribution_id,
            job_generation,
            item_generation,
            location_generation,
            source_generation,
            items,
            None,
        )
    }

    /// Prepares a batch with the discover-only lock-owner capability granted by
    /// the sealed host composition root.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_dispatch_with_lock_owner_query(
        &self,
        runtime: &ExtensionJobRuntimeV1,
        contribution_id: &str,
        job_generation: u64,
        item_generation: u64,
        location_generation: u64,
        source_generation: u64,
        items: Vec<HostBatchColumnItemV1>,
        lock_owner_query: Option<crate::HostLockOwnerQueryServiceV1>,
    ) -> Result<PreparedBatchColumnDispatchTicketV1, SinglePluginBatchColumnCallErrorV1> {
        if !self.providers.contains_key(contribution_id) {
            return Err(SinglePluginBatchColumnCallErrorV1::MissingContribution {
                contribution_id: contribution_id.to_owned(),
            });
        }
        let mut authority =
            ExtensionJobAuthorityV1::for_direct_batch_column(self.plugin_id, contribution_id)
                .ok_or(SinglePluginBatchColumnCallErrorV1::Runtime(
                    ExtensionJobRuntimeErrorV1::InvalidRequest,
                ))?;
        if lock_owner_query.is_some() {
            if !self.lock_owner_capabilities.contains(contribution_id) {
                return Err(SinglePluginBatchColumnCallErrorV1::Runtime(
                    ExtensionJobRuntimeErrorV1::UnauthorizedAuthority,
                ));
            }
            authority = authority.with_lock_owner_query_for_direct_loader();
        }
        runtime
            .prepare_batch_column_dispatch(BatchColumnRuntimeRequestV1 {
                authority,
                job_generation,
                item_generation,
                location_generation,
                source_generation,
                items,
                lock_owner_query,
            })
            .map_err(SinglePluginBatchColumnCallErrorV1::Runtime)
    }

    /// Invokes a ticket prepared by [`Self::prepare_dispatch`]. The retained
    /// provider is selected only by its registered contribution ID.
    pub fn invoke_prepared(
        &self,
        contribution_id: &str,
        ticket: &mut PreparedBatchColumnDispatchTicketV1,
    ) -> Result<explorer_extension_api::JobTerminalV1, SinglePluginBatchColumnCallErrorV1> {
        let provider = self.providers.get(contribution_id).ok_or_else(|| {
            SinglePluginBatchColumnCallErrorV1::MissingContribution {
                contribution_id: contribution_id.to_owned(),
            }
        })?;
        let permit = self
            .direct_call_guard
            .begin("direct-batch", NativeCallOperationV1::BatchColumnProvider)
            .map_err(|_| {
                SinglePluginBatchColumnCallErrorV1::Runtime(
                    ExtensionJobRuntimeErrorV1::UnauthorizedAuthority,
                )
            })?;
        let terminal = ticket.invoke_once(provider);
        if permit.clear().is_err() {
            ticket.fail_marker_clear();
            return Err(SinglePluginBatchColumnCallErrorV1::Runtime(
                ExtensionJobRuntimeErrorV1::UnauthorizedAuthority,
            ));
        }
        match terminal {
            Ok(terminal) => Ok(terminal),
            Err(error) => {
                ticket.fail_marker_clear();
                Err(SinglePluginBatchColumnCallErrorV1::Runtime(error))
            }
        }
    }

    /// Invokes the retained provider identified by its registered contribution.
    /// Missing contributions return a typed direct-loader error instead of
    /// falling back to an arbitrary provider.
    pub fn run(
        &self,
        contribution_id: &str,
        context: BatchColumnContextV1,
    ) -> Result<explorer_extension_api::JobTerminalV1, SinglePluginBatchColumnCallErrorV1> {
        let provider = self.providers.get(contribution_id).ok_or_else(|| {
            SinglePluginBatchColumnCallErrorV1::MissingContribution {
                contribution_id: contribution_id.to_owned(),
            }
        })?;
        let permit = self
            .direct_call_guard
            .begin("direct-batch", NativeCallOperationV1::BatchColumnProvider)
            .map_err(|_| {
                SinglePluginBatchColumnCallErrorV1::Runtime(
                    ExtensionJobRuntimeErrorV1::UnauthorizedAuthority,
                )
            })?;
        let terminal = provider.invoke(context);
        permit.clear().map_err(|_| {
            SinglePluginBatchColumnCallErrorV1::Runtime(
                ExtensionJobRuntimeErrorV1::UnauthorizedAuthority,
            )
        })?;
        Ok(terminal)
    }

    #[must_use]
    pub fn contains(&self, contribution_id: &str) -> bool {
        self.providers.contains_key(contribution_id)
    }
}

impl SinglePluginVisualMeasureRuntimeV1 {
    /// Calls a retained folder-size contribution from its background-worker
    /// owner. This is the only direct visual call that receives a filesystem
    /// path in the P0 slice.
    pub fn measure_folder_size(
        &mut self,
        contribution_id: &str,
        request: FolderSizeMeasureRequestV1,
    ) -> Result<FolderSizeMeasureResultV1, SinglePluginVisualColumnCallErrorV1> {
        let column = self.columns.get(contribution_id).ok_or_else(|| {
            SinglePluginVisualColumnCallErrorV1::UnknownMeasureContribution(
                contribution_id.to_owned(),
            )
        })?;
        let permit = self
            .direct_call_guard
            .begin("direct-measure", NativeCallOperationV1::VisualMeasure)
            .map_err(|_| {
                SinglePluginVisualColumnCallErrorV1::UnknownMeasureContribution(
                    contribution_id.to_owned(),
                )
            })?;
        let result = column.measure_folder_size(request);
        permit.clear().map_err(|_| {
            SinglePluginVisualColumnCallErrorV1::UnknownMeasureContribution(
                contribution_id.to_owned(),
            )
        })?;
        Ok(result)
    }
}

impl SinglePluginVisualRenderRuntimeV1 {
    /// Calls the retained renderer from its bounded host worker with a copied,
    /// public data-only snapshot. GPUI paints the returned plan separately.
    pub fn render(
        &mut self,
        contribution_id: &str,
        context: CellRenderContextV1,
    ) -> Result<CellRenderPlanV1, SinglePluginVisualColumnCallErrorV1> {
        let current_thread = std::thread::current().id();
        match self.owner_thread {
            Some(owner) if owner != current_thread => {
                return Err(SinglePluginVisualColumnCallErrorV1::WrongRenderThread);
            }
            None => self.owner_thread = Some(current_thread),
            Some(_) => {}
        }
        let column = self.columns.get(contribution_id).ok_or_else(|| {
            SinglePluginVisualColumnCallErrorV1::UnknownRenderContribution(
                contribution_id.to_owned(),
            )
        })?;
        let grant = self.grants.get(contribution_id).ok_or_else(|| {
            SinglePluginVisualColumnCallErrorV1::UnknownRenderContribution(
                contribution_id.to_owned(),
            )
        })?;
        self.runtime_authority
            .revalidate(grant, AuthorityAdapterV1::Renderer)
            .map_err(|_| {
                SinglePluginVisualColumnCallErrorV1::UnknownRenderContribution(
                    contribution_id.to_owned(),
                )
            })?;
        let permit = self
            .direct_call_guard
            .begin("direct-render", NativeCallOperationV1::VisualRender)
            .map_err(|_| {
                SinglePluginVisualColumnCallErrorV1::UnknownRenderContribution(
                    contribution_id.to_owned(),
                )
            })?;
        let result = column.render(context);
        self.runtime_authority
            .revalidate(grant, AuthorityAdapterV1::Renderer)
            .map_err(|_| {
                SinglePluginVisualColumnCallErrorV1::UnknownRenderContribution(
                    contribution_id.to_owned(),
                )
            })?;
        permit.clear().map_err(|_| {
            SinglePluginVisualColumnCallErrorV1::UnknownRenderContribution(
                contribution_id.to_owned(),
            )
        })?;
        Ok(result)
    }
}

impl SinglePluginSizeMapViewRuntimeV1 {
    /// Reports whether the direct DLL supplied a retained renderer for this
    /// view-mode contribution. A descriptor by itself is not sufficient to
    /// activate a Size Map in the application.
    #[must_use]
    pub fn has_view_contribution(&self, contribution_id: &str) -> bool {
        self.views.contains_key(contribution_id)
    }

    /// Calls the retained Size Map renderer on its bounded host worker with a
    /// copied node snapshot. GPUI owns painting, selection, navigation, and
    /// final rectangle clipping.
    pub fn render(
        &mut self,
        contribution_id: &str,
        context: SizeMapRenderContextV1,
    ) -> Result<SizeMapRenderPlanV1, SinglePluginSizeMapViewCallErrorV1> {
        let current_thread = std::thread::current().id();
        match self.owner_thread {
            Some(owner) if owner != current_thread => {
                return Err(SinglePluginSizeMapViewCallErrorV1::WrongRenderThread);
            }
            None => self.owner_thread = Some(current_thread),
            Some(_) => {}
        }
        let view = self.views.get(contribution_id).ok_or_else(|| {
            SinglePluginSizeMapViewCallErrorV1::UnknownViewContribution(contribution_id.to_owned())
        })?;
        let callback_error = || {
            SinglePluginSizeMapViewCallErrorV1::Plugin(AbiErrorV1::new(
                AbiErrorCodeV1::CALLBACK_UNAVAILABLE,
                ROOT_MODULE_CONTRACT_ID_V1,
                0,
            ))
        };
        let grant = self
            .grants
            .get(contribution_id)
            .ok_or_else(callback_error)?;
        self.runtime_authority
            .revalidate(grant, AuthorityAdapterV1::Renderer)
            .map_err(|_| callback_error())?;
        let permit = self
            .direct_call_guard
            .begin("direct-size-map", NativeCallOperationV1::VisualRender)
            .map_err(|_| callback_error())?;
        let plan = view.render_size_map(context).into_result();
        self.runtime_authority
            .revalidate(grant, AuthorityAdapterV1::Renderer)
            .map_err(|_| callback_error())?;
        permit.clear().map_err(|_| callback_error())?;
        plan.map_err(SinglePluginSizeMapViewCallErrorV1::Plugin)
    }
}

/// Loads the direct development DLL and moves each registered visual object
/// into its contribution-kind-specific single-owner runtime map.
pub(crate) fn load_single_plugin_visual_column_runtime(
    path: &Path,
    markers: Arc<PluginCallGuardStoreV1>,
) -> Result<SinglePluginVisualColumnRuntimeV1, SinglePluginLoadErrorV1> {
    if !path.is_absolute() {
        return Err(SinglePluginLoadErrorV1::PathMustBeAbsolute);
    }
    if !path.is_file() {
        return Err(SinglePluginLoadErrorV1::PathDoesNotExist);
    }
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(NATIVE_LIBRARY_EXTENSION))
    {
        return Err(SinglePluginLoadErrorV1::PathMustBeDll);
    }

    let root = load_root_from_path(path, "single-plugin")
        .map_err(|error| SinglePluginLoadErrorV1::LoadFailed(error.to_string()))?;
    let metadata = ExtensionHost::new().validate_root(root).map_err(|error| {
        SinglePluginLoadErrorV1::LoadFailed(format!("invalid root data: {error:?}"))
    })?;
    let direct_call_guard = DirectPluginCallGuardV1::from_metadata(metadata, markers);
    if direct_call_guard.denies_any_direct_callback() {
        return Err(SinglePluginLoadErrorV1::BlockedBySafeMode);
    }
    let registrar_permit = direct_call_guard
        .begin("direct-registrar", NativeCallOperationV1::Registrar)
        .map_err(|_| SinglePluginLoadErrorV1::BlockedBySafeMode)?;
    let output = invoke_registrar(root).map_err(|error| {
        SinglePluginLoadErrorV1::LoadFailed(format!("registrar rejected: {error:?}"))
    });
    registrar_permit.clear().map_err(|_| {
        SinglePluginLoadErrorV1::LoadFailed(
            "direct plugin registrar marker could not clear".to_owned(),
        )
    })?;
    let output = output?;

    if output.outcome.registered_interface_count as usize != output.contributions.len() {
        return Err(SinglePluginLoadErrorV1::LoadFailed(
            "registrar reported a contribution count different from its descriptors".to_owned(),
        ));
    }

    let summary = SinglePluginLoadSummaryV1 {
        plugin_id: metadata.plugin_id,
        contributions: output
            .contributions
            .iter()
            .map(|contribution| SinglePluginContributionSummaryV1 {
                contribution_id: contribution.contribution_id.clone().into_string(),
                kind: contribution.kind,
            })
            .collect(),
    };
    let mut measure_columns = BTreeMap::new();
    let mut render_columns = BTreeMap::new();
    let mut size_map_views = BTreeMap::new();
    let mut batch_column_providers = BTreeMap::new();
    let mut batch_folder_admission = BTreeMap::new();
    let mut virtual_folder_providers = BTreeMap::new();
    let mut batch_lock_owner_capabilities = BTreeSet::new();
    let renderer_authority = Arc::new(RuntimeAuthorityV1::new().map_err(|_| {
        SinglePluginLoadErrorV1::LoadFailed("runtime renderer authority unavailable".to_owned())
    })?);
    let mut renderer_grants = BTreeMap::new();
    for contribution in output.contributions.into_iter() {
        let contribution_id = contribution.contribution_id.into_string();
        let folder_admission = contribution.folder_admission.into_option();
        if folder_admission.is_some()
            && (contribution.kind != RegisteredContributionKindV1::COLUMN
                || matches!(contribution.batch_column_provider, ROption::RNone))
        {
            return Err(SinglePluginLoadErrorV1::LoadFailed(format!(
                "folder admission on non-batch column contribution {contribution_id:?}"
            )));
        }
        if let Some(object) = contribution.visual_column.into_option() {
            let target = if contribution.kind == RegisteredContributionKindV1::COLUMN {
                &mut measure_columns
            } else if contribution.kind == RegisteredContributionKindV1::GPUI_RENDERER {
                &mut render_columns
            } else {
                return Err(SinglePluginLoadErrorV1::LoadFailed(format!(
                    "visual column contribution {contribution_id:?} has a non-column kind"
                )));
            };
            if target.insert(contribution_id.clone(), object).is_some() {
                return Err(SinglePluginLoadErrorV1::LoadFailed(format!(
                    "registrar returned duplicate visual contribution {contribution_id:?}"
                )));
            }
            if contribution.kind == RegisteredContributionKindV1::GPUI_RENDERER {
                let grant = renderer_authority
                    .issue(AuthorityClaimsV1 {
                        package_id: direct_call_guard.package_id.clone(),
                        feature_id: "direct-renderer".to_owned(),
                        interface_id: contribution_id.clone(),
                        incarnation: 1,
                        capability: "gpui.render".to_owned(),
                        authorized_root_sha256: direct_call_guard.digest.clone(),
                        location_generation: 1,
                        item_generation: 1,
                        refresh_generation: 1,
                        container_generation: 1,
                        job_generation: 1,
                    })
                    .map_err(|_| {
                        SinglePluginLoadErrorV1::LoadFailed(format!(
                            "renderer authority rejected {contribution_id:?}"
                        ))
                    })?;
                renderer_grants.insert(contribution_id.clone(), grant);
            }
        }
        if let Some(view) = contribution.size_map_view.into_option() {
            if contribution.kind != RegisteredContributionKindV1::VIEW_MODE {
                return Err(SinglePluginLoadErrorV1::LoadFailed(format!(
                    "Size Map view contribution {contribution_id:?} has a non-view kind"
                )));
            }
            if size_map_views
                .insert(contribution_id.clone(), view)
                .is_some()
            {
                return Err(SinglePluginLoadErrorV1::LoadFailed(format!(
                    "registrar returned duplicate Size Map view contribution {contribution_id:?}"
                )));
            }
            let grant = renderer_authority
                .issue(AuthorityClaimsV1 {
                    package_id: direct_call_guard.package_id.clone(),
                    feature_id: "direct-renderer".to_owned(),
                    interface_id: contribution_id.clone(),
                    incarnation: 1,
                    capability: "gpui.render".to_owned(),
                    authorized_root_sha256: direct_call_guard.digest.clone(),
                    location_generation: 1,
                    item_generation: 1,
                    refresh_generation: 1,
                    container_generation: 1,
                    job_generation: 1,
                })
                .map_err(|_| {
                    SinglePluginLoadErrorV1::LoadFailed(format!(
                        "view renderer authority rejected {contribution_id:?}"
                    ))
                })?;
            renderer_grants.insert(contribution_id.clone(), grant);
        }
        if let Some(provider) = contribution.batch_column_provider.into_option() {
            if contribution.kind != RegisteredContributionKindV1::COLUMN {
                return Err(SinglePluginLoadErrorV1::LoadFailed(format!(
                    "batch-column provider contribution {contribution_id:?} has a non-column kind"
                )));
            }
            if batch_column_providers
                .insert(contribution_id.clone(), provider)
                .is_some()
            {
                return Err(SinglePluginLoadErrorV1::LoadFailed(format!(
                    "registrar returned duplicate batch-column contribution {contribution_id:?}"
                )));
            }
            if let Some(policy) = folder_admission {
                batch_folder_admission.insert(contribution_id.clone(), policy);
            }
            if contribution
                .required_capabilities
                .iter()
                .any(|capability| is_public_lock_owner_query_capability(capability.as_str()))
            {
                batch_lock_owner_capabilities.insert(contribution_id.clone());
            }
        }
        if let Some(provider) = contribution.virtual_folder_provider.into_option() {
            if contribution.kind != RegisteredContributionKindV1::RESOURCE {
                return Err(SinglePluginLoadErrorV1::LoadFailed(format!(
                    "virtual-folder provider contribution {contribution_id:?} has a non-resource kind"
                )));
            }
            if !contribution
                .required_capabilities
                .iter()
                .any(|capability| capability.as_str() == "filesystem.read")
            {
                return Err(SinglePluginLoadErrorV1::LoadFailed(format!(
                    "virtual-folder provider contribution {contribution_id:?} lacks filesystem.read"
                )));
            }
            if !contribution
                .required_capabilities
                .iter()
                .any(|capability| capability.as_str() == "filesystem.write")
            {
                return Err(SinglePluginLoadErrorV1::LoadFailed(format!(
                    "virtual-folder mutation provider contribution {contribution_id:?} lacks filesystem.write"
                )));
            }
            if virtual_folder_providers
                .insert(contribution_id.clone(), provider)
                .is_some()
            {
                return Err(SinglePluginLoadErrorV1::LoadFailed(format!(
                    "registrar returned duplicate virtual-folder contribution {contribution_id:?}"
                )));
            }
        }
    }

    Ok(SinglePluginVisualColumnRuntimeV1 {
        summary,
        measure_columns,
        render_columns,
        size_map_views,
        batch_column_providers,
        batch_folder_admission,
        virtual_folder_providers,
        batch_lock_owner_capabilities,
        renderer_authority,
        renderer_grants,
        direct_call_guard,
    })
}

fn is_public_lock_owner_query_capability(capability: &str) -> bool {
    capability == "lock-owner.query"
}

struct ResidentLoadStateV1 {
    entries: BTreeMap<String, ResidentLoadEntryV1>,
}

enum ResidentLoadEntryV1 {
    Attempting,
    Loaded(LoadedPackageRootsV1),
    Rejected,
}

fn resident_load_state()
-> Result<std::sync::MutexGuard<'static, ResidentLoadStateV1>, ExtensionDllLoadErrorV1> {
    RESIDENT_LOAD_STATE
        .get_or_init(|| {
            Mutex::new(ResidentLoadStateV1 {
                entries: BTreeMap::new(),
            })
        })
        .lock()
        .map_err(|_| ExtensionDllLoadErrorV1::ResidentStatePoisoned)
}

/// One ABI- and manifest-validated root. It exposes no registrar dispatch.
#[derive(Clone)]
pub(crate) struct LoadedExtensionRootV1 {
    entrypoint_id: String,
    root_contract_id: &'static str,
    entrypoint_path: String,
    metadata: PluginMetadataV1,
    #[allow(
        dead_code,
        reason = "task 3.4 owns registrar dispatch from this validated handle"
    )]
    root: ExtensionRootModuleV1_Ref,
}

impl fmt::Debug for LoadedExtensionRootV1 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LoadedExtensionRootV1")
            .field("entrypoint_id", &self.entrypoint_id)
            .field("root_contract_id", &self.root_contract_id)
            .field("entrypoint_path", &self.entrypoint_path)
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

#[allow(
    dead_code,
    reason = "task 3.5 consumes the remaining validated root metadata"
)]
impl LoadedExtensionRootV1 {
    /// Returns the manifest Rust entrypoint identifier bound to this root.
    #[must_use]
    pub(crate) fn entrypoint_id(&self) -> &str {
        &self.entrypoint_id
    }

    /// Returns the fixed SDK root-contract identifier bound to this DLL.
    #[must_use]
    pub(crate) fn root_contract_id(&self) -> &str {
        self.root_contract_id
    }

    /// Returns the sealed manifest path bound to this DLL.
    #[must_use]
    pub(crate) fn entrypoint_path(&self) -> &str {
        &self.entrypoint_path
    }

    /// Returns the validated plugin and primary-interface identities.
    #[must_use]
    pub(crate) const fn metadata(&self) -> PluginMetadataV1 {
        self.metadata
    }
}

/// Invokes a root registrar only while the caller holds a live durable marker.
///
/// This is the sole non-test raw ABI dispatch seam. The raw root reference is
/// never exposed outside this module.
pub(crate) fn invoke_guarded_registrar(
    root: &LoadedExtensionRootV1,
    _guard: &PluginCallGuardV1,
) -> Result<RegistrarOutputV1, HostRegistrationErrorV1> {
    invoke_registrar(root.root)
}

/// Invokes the SDK-owned registrar factory after a caller has completed root
/// validation. The direct single-plugin slice and marker-guarded package path
/// intentionally share this one ABI dispatch implementation.
fn invoke_registrar(
    root: ExtensionRootModuleV1_Ref,
) -> Result<RegistrarOutputV1, HostRegistrationErrorV1> {
    root.create_registrar()
        .create()
        .into_result()
        .map_err(|error| {
            if error.code == AbiErrorCodeV1::CALLBACK_PANICKED {
                HostRegistrationErrorV1::Panicked(error)
            } else {
                HostRegistrationErrorV1::Plugin(error)
            }
        })
        .and_then(|registrar| {
            registrar
                .register(registrar_request_v1())
                .into_result()
                .map_err(|error| {
                    if error.code == AbiErrorCodeV1::CALLBACK_PANICKED {
                        HostRegistrationErrorV1::Panicked(error)
                    } else {
                        HostRegistrationErrorV1::Plugin(error)
                    }
                })
        })
        .and_then(|output| {
            let raw_status = output.outcome.status.into_raw();
            if raw_status == RegistrationStatusV1::ACCEPTED.into_raw() {
                Ok(output)
            } else {
                let code = if raw_status == RegistrationStatusV1::REJECTED.into_raw() {
                    AbiErrorCodeV1::REGISTRATION_OUTCOME_REJECTED
                } else if raw_status == 0 {
                    AbiErrorCodeV1::MALFORMED_REGISTRATION_OUTCOME
                } else {
                    AbiErrorCodeV1::UNKNOWN_REGISTRATION_OUTCOME
                };
                Err(HostRegistrationErrorV1::Plugin(AbiErrorV1::new(
                    code,
                    ROOT_MODULE_CONTRACT_ID_V1,
                    raw_status,
                )))
            }
        })
}

/// All validated Rust roots for one package.
#[derive(Clone, Debug)]
pub(crate) struct LoadedPackageRootsV1 {
    package_id: String,
    #[allow(
        dead_code,
        reason = "lifecycle diagnostics retain the selected package version"
    )]
    package_version: String,
    sealed_manifest_digest: String,
    roots: Vec<LoadedExtensionRootV1>,
}

#[allow(
    dead_code,
    reason = "task 3.5 consumes remaining package-root metadata"
)]
impl LoadedPackageRootsV1 {
    fn bound_to(
        resolved: &ResolvedPackageV1<'_>,
        sealed_manifest_digest: String,
        roots: Vec<LoadedExtensionRootV1>,
    ) -> Self {
        Self {
            package_id: resolved.manifest().package.id.clone(),
            package_version: resolved.manifest().package.version.clone(),
            sealed_manifest_digest,
            roots,
        }
    }

    /// Returns the resolved package identifier bound to this set.
    #[must_use]
    pub(crate) fn package_id(&self) -> &str {
        &self.package_id
    }

    /// Returns the resolved package version bound to this set.
    #[must_use]
    pub(crate) fn package_version(&self) -> &str {
        &self.package_version
    }

    /// Returns the sealed source-manifest digest bound to this set.
    #[must_use]
    pub(crate) fn sealed_manifest_digest(&self) -> &str {
        &self.sealed_manifest_digest
    }
    /// Returns roots in canonical Rust entrypoint-ID order.
    #[must_use]
    pub(crate) fn roots(&self) -> &[LoadedExtensionRootV1] {
        &self.roots
    }
}

/// Typed pre-callback DLL loading failure.
#[derive(Debug, Error)]
#[allow(
    dead_code,
    reason = "platform-specific loader errors remain part of the private loader"
)]
pub(crate) enum ExtensionDllLoadErrorV1 {
    /// The process-global resident-load state was poisoned by a prior panic.
    #[error("resident extension DLL load state is poisoned")]
    ResidentStatePoisoned,
    /// The sealed package generation is currently loading or has already loaded.
    #[error("sealed package generation {sealed_manifest_digest} was already attempted")]
    AlreadyAttempted { sealed_manifest_digest: String },
    /// A prior guard or DLL mapping failure permanently rejected this generation.
    #[error("sealed package generation {sealed_manifest_digest} was previously rejected")]
    PreviouslyRejected { sealed_manifest_digest: String },
    /// The sealed package declares another manifest ABI revision.
    #[error("package {package_id:?} declares manifest ABI schema {actual}, expected {expected}")]
    ManifestAbiSchemaMismatch {
        package_id: String,
        actual: u32,
        expected: u32,
    },
    /// A Rust entrypoint targets a different SDK major.
    #[error(
        "package {package_id:?} Rust entrypoint {entrypoint_id:?} declares SDK major {actual}, expected {expected}"
    )]
    EntrypointSdkMajorMismatch {
        package_id: String,
        entrypoint_id: String,
        actual: u16,
        expected: u16,
    },
    /// More than one Rust entrypoint resolves to the same sealed DLL path.
    #[error("package {package_id:?} declares duplicate Rust DLL path {entrypoint:?}")]
    DuplicateRustEntrypointPath {
        package_id: String,
        entrypoint: String,
    },
    /// A Rust entrypoint declares a root contract other than the fixed SDK v1 contract.
    #[error(
        "package {package_id:?} Rust entrypoint {entrypoint_id:?} declares root contract namespace={actual_namespace} value={actual_value}, expected the SDK v1 root contract"
    )]
    RootContractMismatch {
        package_id: String,
        entrypoint_id: String,
        actual_namespace: u32,
        actual_value: u64,
    },
    /// A GPUI package omitted the fingerprint required by its own declaration.
    #[error("GPUI package {package_id:?} omitted sdk.ui_abi_fingerprint")]
    ManifestGpuiFingerprintMissing { package_id: String },
    /// A GPUI package's fingerprint is not exactly the host SDK fingerprint.
    #[error(
        "GPUI fingerprint mismatch: host bundle {host_bundle_id:?} fingerprint {host_fingerprint}, plugin bundle {plugin_bundle_id:?} fingerprint {plugin_fingerprint}"
    )]
    GpuiFingerprintMismatch {
        host_bundle_id: String,
        host_fingerprint: String,
        plugin_bundle_id: String,
        plugin_fingerprint: String,
    },
    /// A data-only package exposed a binary UI fingerprint.
    #[error("data-only root {entrypoint_id:?} unexpectedly reports a UI ABI fingerprint")]
    UnexpectedBinaryUiFingerprint { entrypoint_id: String },
    /// A GPUI package's root omitted the required binary UI fingerprint tail.
    #[error("GPUI root {entrypoint_id:?} omitted its binary UI ABI fingerprint")]
    MissingBinaryUiFingerprint { entrypoint_id: String },
    /// The GPUI DLL fingerprint disagreed with its sealed manifest or host SDK.
    #[error(
        "binary UI fingerprint mismatch for entrypoint {entrypoint_id:?}: host bundle {host_bundle_id:?} fingerprint {host_fingerprint}, plugin bundle {plugin_bundle_id:?} manifest fingerprint {manifest_fingerprint}"
    )]
    BinaryUiFingerprintMismatch {
        entrypoint_id: String,
        host_bundle_id: String,
        host_fingerprint: String,
        plugin_bundle_id: String,
        manifest_fingerprint: String,
    },
    /// The checked sealed activation did not expose the declared DLL payload.
    #[error(
        "sealed Rust DLL payload {entrypoint:?} for entrypoint {entrypoint_id:?} is unavailable"
    )]
    SealedPayloadUnavailable {
        entrypoint_id: String,
        entrypoint: String,
    },
    /// The sealed manifest could not be canonicalized for package binding.
    #[error("could not canonicalize sealed manifest for package {package_id:?}: {source}")]
    CanonicalManifestDigest {
        package_id: String,
        #[source]
        source: PackageManifestErrorV1,
    },
    /// The sealed generation could not be revalidated and leased for loading.
    #[error("could not open a sealed package activation guard: {0}")]
    ActivationGuard(#[source] PackageValidationErrorV1),
    /// The current host has no native-library loader (only Windows and Unix do).
    #[error("native extension library loading is not supported on this platform")]
    UnsupportedPlatform,
    /// Windows rejected loading the sealed DLL with restricted dependency search.
    #[error("could not load Rust DLL for entrypoint {entrypoint_id:?}: {source}")]
    DynamicLibraryLoad {
        entrypoint_id: String,
        #[source]
        source: libloading::Error,
    },
    /// The DLL did not export a compatible `abi_stable` root header or layout.
    #[error("invalid abi_stable root for entrypoint {entrypoint_id:?}: {source}")]
    AbiStable {
        entrypoint_id: String,
        #[source]
        source: LibraryError,
    },
    /// Required root data was incompatible before any registrar callback.
    #[error("invalid root data for entrypoint {entrypoint_id:?}: {error:?}")]
    RootValidation {
        entrypoint_id: String,
        error: HostRegistrationErrorV1,
    },
    /// The build-time host fingerprint artifact is invalid.
    #[error("the build-time host UI ABI fingerprint artifact is invalid")]
    InvalidHostUiFingerprintArtifact,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UiAbiFingerprintArtifactV1 {
    bundle_id: String,
    fingerprint: String,
}

#[derive(Debug)]
struct HostUiAbiFingerprintV1 {
    bundle_id: String,
    fingerprint: String,
    bytes: [u8; 32],
}

fn host_ui_abi_fingerprint() -> Result<&'static HostUiAbiFingerprintV1, ExtensionDllLoadErrorV1> {
    match HOST_UI_ABI_FINGERPRINT.get_or_init(parse_host_ui_abi_fingerprint) {
        Ok(fingerprint) => Ok(fingerprint),
        Err(()) => Err(ExtensionDllLoadErrorV1::InvalidHostUiFingerprintArtifact),
    }
}

fn parse_host_ui_abi_fingerprint() -> Result<HostUiAbiFingerprintV1, ()> {
    let artifact: UiAbiFingerprintArtifactV1 =
        serde_json::from_str(HOST_UI_ABI_FINGERPRINT_ARTIFACT).map_err(|_| ())?;
    let bytes = UiAbiFingerprintV1::from_lower_hex(&artifact.fingerprint)
        .ok_or(())?
        .bytes();
    if artifact.bundle_id.is_empty() {
        return Err(());
    }
    Ok(HostUiAbiFingerprintV1 {
        bundle_id: artifact.bundle_id,
        fingerprint: artifact.fingerprint,
        bytes,
    })
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "the absolute DLL path and abi_stable exported header are validated before their references escape"
)]
fn load_root_from_path(
    path: &Path,
    entrypoint_id: &str,
) -> Result<ExtensionRootModuleV1_Ref, ExtensionDllLoadErrorV1> {
    use libloading::os::windows::{
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library,
    };

    debug_assert!(path.is_absolute(), "DLL paths are validated as absolute");
    let library = unsafe {
        Library::load_with_flags(
            path,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    }
    .map_err(|source| ExtensionDllLoadErrorV1::DynamicLibraryLoad {
        entrypoint_id: entrypoint_id.to_owned(),
        source,
    })?;

    // `AbiHeaderRef` and every root field can contain references into the DLL.
    // Keep the map process-resident even after a compatibility failure, matching
    // abi_stable's own no-unload safety rule and avoiding a DLL detach callback.
    let library: &'static Library = Box::leak(Box::new(library));
    let header = unsafe {
        *library
            .get::<AbiHeaderRef>(ROOT_MODULE_LOADER_NAME_WITH_NUL.as_bytes())
            .map_err(|source| ExtensionDllLoadErrorV1::DynamicLibraryLoad {
                entrypoint_id: entrypoint_id.to_owned(),
                source,
            })?
    }
    .upgrade()
    .map_err(|source| ExtensionDllLoadErrorV1::AbiStable {
        entrypoint_id: entrypoint_id.to_owned(),
        source,
    })?;
    header
        .ensure_layout::<ExtensionRootModuleV1_Ref>()
        .map_err(|source| ExtensionDllLoadErrorV1::AbiStable {
            entrypoint_id: entrypoint_id.to_owned(),
            source,
        })?;
    unsafe { header.init_root_module_with_unchecked_layout::<ExtensionRootModuleV1_Ref>() }
        .map_err(|source| ExtensionDllLoadErrorV1::AbiStable {
            entrypoint_id: entrypoint_id.to_owned(),
            source,
        })?
        .initialization()
        .map_err(|source| ExtensionDllLoadErrorV1::AbiStable {
            entrypoint_id: entrypoint_id.to_owned(),
            source,
        })
}

/// File extension of a native plugin library on this host (`dll` / `so`).
pub(crate) const NATIVE_LIBRARY_EXTENSION: &str = if cfg!(windows) { "dll" } else { "so" };

/// Linux `.so` counterpart of the restricted-search `LoadLibraryExW` above.
///
/// The path is absolute (validated by callers), so `dlopen` never consults `LD_LIBRARY_PATH` or
/// the default search path for the plugin itself. `RTLD_NOW` resolves every symbol up front so a
/// missing import fails here instead of on the first callback, and `RTLD_LOCAL` keeps the
/// plugin's symbols out of the global namespace other plugins resolve against. Sealed package
/// directories are read-only while an activation guard is held, so the mapped bytes are the
/// validated ones.
#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "the absolute .so path and abi_stable exported header are validated before their references escape"
)]
fn load_root_from_path(
    path: &Path,
    entrypoint_id: &str,
) -> Result<ExtensionRootModuleV1_Ref, ExtensionDllLoadErrorV1> {
    use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};

    debug_assert!(path.is_absolute(), "plugin paths are validated as absolute");
    // SAFETY: loading runs the library's ELF constructors. Callers only reach this with a
    // validated sealed payload or an explicitly selected developer plugin, inside the native
    // call guard that records a crash marker first.
    let library =
        unsafe { Library::open(Some(path), RTLD_NOW | RTLD_LOCAL) }.map_err(|source| {
            ExtensionDllLoadErrorV1::DynamicLibraryLoad {
                entrypoint_id: entrypoint_id.to_owned(),
                source,
            }
        })?;

    // Same no-unload rule as Windows: root fields can point into the mapping.
    let library: &'static Library = Box::leak(Box::new(library));
    let header = unsafe {
        *library
            .get::<AbiHeaderRef>(ROOT_MODULE_LOADER_NAME_WITH_NUL.as_bytes())
            .map_err(|source| ExtensionDllLoadErrorV1::DynamicLibraryLoad {
                entrypoint_id: entrypoint_id.to_owned(),
                source,
            })?
    }
    .upgrade()
    .map_err(|source| ExtensionDllLoadErrorV1::AbiStable {
        entrypoint_id: entrypoint_id.to_owned(),
        source,
    })?;
    header
        .ensure_layout::<ExtensionRootModuleV1_Ref>()
        .map_err(|source| ExtensionDllLoadErrorV1::AbiStable {
            entrypoint_id: entrypoint_id.to_owned(),
            source,
        })?;
    unsafe { header.init_root_module_with_unchecked_layout::<ExtensionRootModuleV1_Ref>() }
        .map_err(|source| ExtensionDllLoadErrorV1::AbiStable {
            entrypoint_id: entrypoint_id.to_owned(),
            source,
        })?
        .initialization()
        .map_err(|source| ExtensionDllLoadErrorV1::AbiStable {
            entrypoint_id: entrypoint_id.to_owned(),
            source,
        })
}

#[cfg(not(any(windows, unix)))]
fn load_root_from_path(
    _: &Path,
    _: &str,
) -> Result<ExtensionRootModuleV1_Ref, ExtensionDllLoadErrorV1> {
    Err(ExtensionDllLoadErrorV1::UnsupportedPlatform)
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc, Barrier,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::Duration,
    };

    use abi_stable::{
        prefix_type::PrefixTypeTrait,
        std_types::{ROption, RResult, RVec},
    };
    use explorer_extension_api::{
        AbiErrorV1, ExtensionRegistrarImplementationV1, ExtensionRootModuleV1, PluginMetadataV1,
        RegistrarFactoryV1, RegistrarOutputV1, RegistrarRequestV1, RegistrationOutcomeV1,
        SizeMapRenderContextV1, SizeMapRenderPlanV1, SizeMapViewImplementationV1,
        SizeMapViewObjectV1, StableIdV1, UiAbiFingerprintV1,
    };
    use serde_json::json;

    use super::*;

    const PLUGIN_ID: StableIdV1 = StableIdV1::new(crate::extension_id_namespace_v1(), 100);
    const INTERFACE_ID: StableIdV1 = StableIdV1::new(crate::extension_id_namespace_v1(), 101);
    fn host_fingerprint() -> &'static str {
        host_ui_abi_fingerprint()
            .expect("build-time artifact is valid")
            .fingerprint
            .as_str()
    }

    #[test]
    fn public_lock_owner_capability_uses_the_manifest_hyphenated_spelling() {
        assert!(is_public_lock_owner_query_capability("lock-owner.query"));
        assert!(!is_public_lock_owner_query_capability("lock_owner.query"));
    }

    #[test]
    fn direct_visual_worker_owners_are_send() {
        fn assert_send<T: Send>() {}

        assert_send::<SinglePluginVisualMeasureRuntimeV1>();
        assert_send::<SinglePluginVisualRenderRuntimeV1>();
        assert_send::<SinglePluginSizeMapViewRuntimeV1>();
    }

    #[test]
    fn explicit_7z_dll_smoke_enumerates_through_production_host_stream_when_configured() {
        let (Some(dll), Some(archive)) = (
            std::env::var_os("SUPEREXPLORER_7Z_SMOKE_DLL"),
            std::env::var_os("SUPEREXPLORER_7Z_SMOKE_ARCHIVE"),
        ) else {
            return;
        };
        let directory = tempfile::tempdir().expect("marker directory");
        let markers =
            PluginCallGuardStoreV1::open(directory.path().join("markers"), Duration::ZERO)
                .expect("markers");
        let loaded = load_single_plugin_visual_column_runtime(Path::new(&dll), markers)
            .expect("load 7z DLL");
        let (_, _, _, _, _, virtual_folders) = loaded.into_parts_with_virtual_folders();
        assert!(virtual_folders.contains("rust-7z:resource"));
        let password = std::env::var("SUPEREXPLORER_7Z_SMOKE_PASSWORD").ok();
        let secret = || {
            password
                .as_ref()
                .and_then(|password| {
                    crate::mint_virtual_secret_v1(password.encode_utf16().collect())
                        .map(ROption::RSome)
                })
                .unwrap_or(ROption::RNone)
        };
        if password.is_some() {
            let missing = virtual_folders
                .enumerate(
                    "rust-7z:resource",
                    VirtualEnumerateRequestV1 {
                        container: crate::open_virtual_container_input_v1(Path::new(&archive), 1)
                            .expect("open encrypted archive without password"),
                        container_generation: 1,
                        source_generation: 1,
                        parent_components: RVec::new(),
                        maximum_entries: 128,
                        reserved: 0,
                        secret: ROption::RNone,
                    },
                )
                .expect("invoke encrypted provider without password");
            assert_eq!(
                missing.status,
                explorer_extension_api::VirtualProviderStatusV1::PASSWORD_REQUIRED
            );
            let wrong = virtual_folders
                .enumerate(
                    "rust-7z:resource",
                    VirtualEnumerateRequestV1 {
                        container: crate::open_virtual_container_input_v1(Path::new(&archive), 1)
                            .expect("open encrypted archive with wrong password"),
                        container_generation: 1,
                        source_generation: 1,
                        parent_components: RVec::new(),
                        maximum_entries: 128,
                        reserved: 0,
                        secret: crate::mint_virtual_secret_v1(
                            "definitely-wrong".encode_utf16().collect(),
                        )
                        .map(ROption::RSome)
                        .unwrap_or(ROption::RNone),
                    },
                )
                .expect("invoke encrypted provider with wrong password");
            assert_eq!(
                wrong.status,
                explorer_extension_api::VirtualProviderStatusV1::FAILED
            );
        }
        let stream = crate::open_virtual_container_input_v1(Path::new(&archive), 1)
            .expect("open archive stream");
        let outcome = virtual_folders
            .enumerate(
                "rust-7z:resource",
                VirtualEnumerateRequestV1 {
                    container: stream,
                    container_generation: 1,
                    source_generation: 1,
                    parent_components: RVec::new(),
                    maximum_entries: 128,
                    reserved: 0,
                    secret: secret(),
                },
            )
            .expect("invoke 7z provider");
        assert_eq!(
            outcome.status,
            explorer_extension_api::VirtualProviderStatusV1::READY
        );
        assert!(!outcome.entries.is_empty());
        let directory = outcome
            .entries
            .iter()
            .find(|entry| entry.kind == explorer_extension_api::VirtualEntryKindV1::DIRECTORY)
            .expect("archive directory");
        let nested = virtual_folders
            .enumerate(
                "rust-7z:resource",
                VirtualEnumerateRequestV1 {
                    container: crate::open_virtual_container_input_v1(Path::new(&archive), 1)
                        .expect("reopen archive stream"),
                    container_generation: 1,
                    source_generation: 1,
                    parent_components: directory.components.clone(),
                    maximum_entries: 128,
                    reserved: 0,
                    secret: secret(),
                },
            )
            .expect("enumerate nested archive directory");
        let file = nested
            .entries
            .iter()
            .find(|entry| entry.kind == explorer_extension_api::VirtualEntryKindV1::FILE)
            .expect("archive file");
        let read = virtual_folders
            .read(
                "rust-7z:resource",
                VirtualReadRequestV1 {
                    container: crate::open_virtual_container_input_v1(Path::new(&archive), 1)
                        .expect("reopen archive stream for entry"),
                    container_generation: 1,
                    source_generation: 1,
                    entry_id: file.id,
                    offset: 0,
                    maximum_bytes: 64 * 1024,
                    reserved: 0,
                    secret: secret(),
                },
            )
            .expect("read archive entry");
        assert_eq!(
            read.status,
            explorer_extension_api::VirtualProviderStatusV1::READY
        );
        assert_eq!(read.bytes.as_slice(), b"hello archive");
        assert!(read.end_of_entry);
        let mutation_root = tempfile::tempdir().expect("mutation directory");
        let mutation_archive = mutation_root.path().join("mutation.7z");
        std::fs::copy(Path::new(&archive), &mutation_archive).expect("copy mutation archive");
        let original_mutation_bytes = std::fs::read(&mutation_archive).expect("original bytes");
        let maximum_staging = std::fs::metadata(&mutation_archive)
            .expect("archive metadata")
            .len()
            .saturating_mul(4)
            .max(1024 * 1024);
        let (staging_output, staging) =
            crate::create_virtual_container_staging_v1(&mutation_archive, 1, maximum_staging, None)
                .expect("create same-volume staging");
        let mut destination = file.components.clone().into_vec();
        *destination.last_mut().expect("file name") = "renamed.txt".into();
        let mutation = virtual_folders
            .mutate(
                "rust-7z:resource",
                VirtualMutationRequestV1 {
                    container: crate::open_virtual_container_input_v1(&mutation_archive, 1)
                        .expect("open mutation input"),
                    staging: staging_output,
                    container_generation: 1,
                    source_generation: 1,
                    steps: vec![explorer_extension_api::VirtualMutationStepV1 {
                        kind: explorer_extension_api::VirtualMutationKindV1::RENAME,
                        entry_id: file.id,
                        destination_components: destination.clone().into(),
                        source: ROption::RNone,
                        source_generation: 0,
                    }]
                    .into(),
                    reserved: 0,
                    secret: secret(),
                },
            )
            .expect("invoke mutation provider");
        assert_eq!(
            mutation.status,
            explorer_extension_api::VirtualProviderStatusV1::READY
        );
        staging.sync().expect("sync staging");
        let staging_path = staging.retain();
        let renamed = virtual_folders
            .enumerate(
                "rust-7z:resource",
                VirtualEnumerateRequestV1 {
                    container: crate::open_virtual_container_input_v1(&staging_path, 2)
                        .expect("open rebuilt staging"),
                    container_generation: 2,
                    source_generation: 2,
                    parent_components: directory.components.clone(),
                    maximum_entries: 128,
                    reserved: 0,
                    secret: secret(),
                },
            )
            .expect("enumerate rebuilt archive");
        assert!(
            renamed
                .entries
                .iter()
                .any(|entry| entry.name == "renamed.txt")
        );
        std::fs::remove_file(staging_path).expect("clean retained staging");

        let failure_step = || explorer_extension_api::VirtualMutationStepV1 {
            kind: explorer_extension_api::VirtualMutationKindV1::RENAME,
            entry_id: file.id,
            destination_components: destination.clone().into(),
            source: ROption::RNone,
            source_generation: 0,
        };
        let quota_failure = crate::commit_virtual_container_mutation_v1(
            &virtual_folders,
            "rust-7z:resource",
            &mutation_archive,
            1,
            vec![failure_step()],
            32,
            None,
            password
                .as_ref()
                .map(|password| password.encode_utf16().collect()),
        );
        assert!(quota_failure.is_err());
        assert_eq!(
            std::fs::read(&mutation_archive).unwrap(),
            original_mutation_bytes
        );
        let cancelled = explorer_model::CancellationToken::new();
        cancelled.cancel();
        let cancellation_failure = crate::commit_virtual_container_mutation_v1(
            &virtual_folders,
            "rust-7z:resource",
            &mutation_archive,
            1,
            vec![failure_step()],
            maximum_staging,
            Some(cancelled),
            password
                .as_ref()
                .map(|password| password.encode_utf16().collect()),
        );
        assert!(cancellation_failure.is_err());
        assert_eq!(
            std::fs::read(&mutation_archive).unwrap(),
            original_mutation_bytes
        );

        for fault in [
            crate::virtual_container_mutation::VirtualMutationFaultV1::Rebuild,
            crate::virtual_container_mutation::VirtualMutationFaultV1::Flush,
            crate::virtual_container_mutation::VirtualMutationFaultV1::Reopen,
            crate::virtual_container_mutation::VirtualMutationFaultV1::Header,
            crate::virtual_container_mutation::VirtualMutationFaultV1::Inventory,
            crate::virtual_container_mutation::VirtualMutationFaultV1::Crc,
        ] {
            let result =
                crate::virtual_container_mutation::commit_virtual_container_mutation_with_fault_v1(
                    &virtual_folders,
                    "rust-7z:resource",
                    &mutation_archive,
                    1,
                    vec![failure_step()],
                    maximum_staging,
                    password
                        .as_ref()
                        .map(|password| password.encode_utf16().collect()),
                    fault,
                );
            assert!(result.is_err(), "fault {fault:?} must fail closed");
            assert_eq!(
                std::fs::read(&mutation_archive).unwrap(),
                original_mutation_bytes,
                "fault {fault:?} changed the original"
            );
            assert!(
                !std::fs::read_dir(mutation_root.path())
                    .unwrap()
                    .any(|entry| {
                        entry
                            .ok()
                            .and_then(|entry| entry.file_name().into_string().ok())
                            .is_some_and(|name| name.ends_with(".staging"))
                    })
            );
        }

        let commit = crate::commit_virtual_container_mutation_v1(
            &virtual_folders,
            "rust-7z:resource",
            &mutation_archive,
            1,
            vec![
                explorer_extension_api::VirtualMutationStepV1 {
                    kind: explorer_extension_api::VirtualMutationKindV1::MOVE,
                    entry_id: directory.id,
                    destination_components: vec!["moved-directory".into()].into(),
                    source: ROption::RNone,
                    source_generation: 0,
                },
                explorer_extension_api::VirtualMutationStepV1 {
                    kind: explorer_extension_api::VirtualMutationKindV1::ADD_FILE,
                    entry_id: StableIdV1::new(crate::extension_id_namespace_v1(), 1),
                    destination_components: vec!["added.txt".into()].into(),
                    source: crate::open_virtual_memory_input_v1(b"added through ABI".to_vec(), 77)
                        .map(ROption::RSome)
                        .unwrap_or(ROption::RNone),
                    source_generation: 77,
                },
                explorer_extension_api::VirtualMutationStepV1 {
                    kind: explorer_extension_api::VirtualMutationKindV1::CREATE_DIRECTORY,
                    entry_id: StableIdV1::new(crate::extension_id_namespace_v1(), 2),
                    destination_components: vec!["new-folder".into()].into(),
                    source: ROption::RNone,
                    source_generation: 0,
                },
            ],
            maximum_staging,
            None,
            password
                .as_ref()
                .map(|password| password.encode_utf16().collect()),
        )
        .expect("verify and atomically commit rebuilt archive");
        assert!(commit.backup.exists());
        assert_ne!(
            std::fs::read(&mutation_archive).unwrap(),
            original_mutation_bytes
        );
        let committed_root = virtual_folders
            .enumerate(
                "rust-7z:resource",
                VirtualEnumerateRequestV1 {
                    container: crate::open_virtual_container_input_v1(
                        &mutation_archive,
                        commit.new_generation,
                    )
                    .expect("open committed archive"),
                    container_generation: commit.new_generation,
                    source_generation: commit.new_generation,
                    parent_components: RVec::new(),
                    maximum_entries: 128,
                    reserved: 0,
                    secret: secret(),
                },
            )
            .expect("enumerate committed root");
        assert_eq!(
            committed_root.status,
            explorer_extension_api::VirtualProviderStatusV1::READY
        );
        assert!(
            committed_root
                .entries
                .iter()
                .any(|entry| entry.name == "added.txt")
        );
        assert!(
            committed_root
                .entries
                .iter()
                .any(|entry| entry.name == "new-folder")
        );
        assert!(
            committed_root
                .entries
                .iter()
                .any(|entry| entry.name == "moved-directory")
        );
        crate::undo_virtual_container_mutation_v1(
            &virtual_folders,
            "rust-7z:resource",
            &mutation_archive,
            &commit.backup,
            commit.new_generation,
            password
                .as_ref()
                .map(|password| password.encode_utf16().collect()),
        )
        .expect("atomically undo whole-container mutation");
        assert_eq!(
            std::fs::read(&mutation_archive).unwrap(),
            original_mutation_bytes
        );
        assert!(!commit.backup.exists());
    }

    struct TestSizeMapView;

    impl SizeMapViewImplementationV1 for TestSizeMapView {
        fn render_size_map(&self, context: SizeMapRenderContextV1) -> SizeMapRenderPlanV1 {
            SizeMapRenderPlanV1::empty(context.snapshot, "test")
        }
    }

    fn test_renderer_authority(
        contribution_id: &str,
    ) -> (
        Arc<RuntimeAuthorityV1>,
        BTreeMap<String, AuthorityEnvelopeV1>,
    ) {
        let runtime = Arc::new(RuntimeAuthorityV1::new().unwrap());
        let grant = runtime
            .issue(AuthorityClaimsV1 {
                package_id: "direct-test".into(),
                feature_id: "direct-renderer".into(),
                interface_id: contribution_id.into(),
                incarnation: 1,
                capability: "gpui.render".into(),
                authorized_root_sha256: "a".repeat(64),
                location_generation: 1,
                item_generation: 1,
                refresh_generation: 1,
                container_generation: 1,
                job_generation: 1,
            })
            .unwrap();
        (runtime, BTreeMap::from([(contribution_id.into(), grant)]))
    }

    #[test]
    fn retained_size_map_renderer_is_distinct_from_an_empty_view_runtime() {
        let directory = tempfile::tempdir().expect("marker directory");
        let markers =
            PluginCallGuardStoreV1::open(directory.path().join("markers"), Duration::ZERO)
                .expect("markers");
        let guard = DirectPluginCallGuardV1::from_metadata(
            PluginMetadataV1 {
                plugin_id: PLUGIN_ID,
                primary_interface_id: INTERFACE_ID,
            },
            markers,
        );
        let empty = SinglePluginSizeMapViewRuntimeV1 {
            views: BTreeMap::new(),
            direct_call_guard: guard.clone(),
            runtime_authority: Arc::new(RuntimeAuthorityV1::new().unwrap()),
            grants: BTreeMap::new(),
            owner_thread: None,
            _single_owner: PhantomData,
        };
        assert!(!empty.has_view_contribution("size-map"));

        let (runtime_authority, grants) = test_renderer_authority("size-map");
        let revoke_authority = Arc::clone(&runtime_authority);
        let mut supplied = SinglePluginSizeMapViewRuntimeV1 {
            views: BTreeMap::from([(
                "size-map".to_owned(),
                SizeMapViewObjectV1::new(TestSizeMapView),
            )]),
            direct_call_guard: guard,
            runtime_authority,
            grants,
            owner_thread: None,
            _single_owner: PhantomData,
        };
        assert!(supplied.has_view_contribution("size-map"));
        let color = explorer_extension_api::CellColorV1::rgba(1, 2, 3, 255);
        let context = SizeMapRenderContextV1 {
            snapshot: explorer_extension_api::ViewSnapshotIdentityV1 {
                location_generation: 1,
                refresh_generation: 1,
                render_revision: 1,
            },
            nodes: Vec::new().into(),
            viewport: explorer_extension_api::SizeMapViewportV1 {
                width_milli: 1_000,
                height_milli: 1_000,
                dpi_milli: 1_000,
            },
            theme: explorer_extension_api::CellThemeV1 {
                foreground: color,
                muted_foreground: color,
                background: color,
                selection_background: color,
                accent: color,
            },
            selected_node_ids: Vec::new().into(),
            settings: "{}".into(),
        };
        assert!(supplied.render("size-map", context.clone()).is_ok());
        let (returned, wrong_thread_error) = thread::spawn({
            let context = context.clone();
            move || {
                let mut renderer = supplied;
                let error = renderer.render("size-map", context).unwrap_err();
                (renderer, error)
            }
        })
        .join()
        .expect("wrong-thread probe must not panic");
        supplied = returned;
        assert_eq!(
            wrong_thread_error,
            SinglePluginSizeMapViewCallErrorV1::WrongRenderThread
        );
        assert_eq!(
            revoke_authority.revoke_feature("direct-test", "direct-renderer"),
            Ok(1)
        );
        assert!(supplied.render("size-map", context).is_err());
    }

    #[test]
    fn recovered_direct_render_marker_denies_the_same_loader_identity() {
        let directory = tempfile::tempdir().expect("marker directory");
        let root = directory.path().join("markers");
        let first = PluginCallGuardStoreV1::open(root.clone(), Duration::ZERO).expect("markers");
        let metadata = PluginMetadataV1 {
            plugin_id: PLUGIN_ID,
            primary_interface_id: INTERFACE_ID,
        };
        let first_identity = DirectPluginCallGuardV1::from_metadata(metadata, Arc::clone(&first));
        let permit = first_identity
            .begin("direct-render", NativeCallOperationV1::VisualRender)
            .expect("pre-armed session marker");
        drop(permit);
        drop(first_identity);
        drop(first);

        let recovered = PluginCallGuardStoreV1::open(root, Duration::ZERO).expect("recovered");
        let recovered_identity = DirectPluginCallGuardV1::from_metadata(metadata, recovered);
        assert!(recovered_identity.denies_any_direct_callback());
    }

    #[test]
    fn direct_render_marker_clears_after_callback() {
        let directory = tempfile::tempdir().expect("marker directory");
        let root = directory.path().join("markers");
        let markers = PluginCallGuardStoreV1::open(root.clone(), Duration::ZERO).expect("markers");
        let identity = DirectPluginCallGuardV1::from_metadata(
            PluginMetadataV1 {
                plugin_id: PLUGIN_ID,
                primary_interface_id: INTERFACE_ID,
            },
            Arc::clone(&markers),
        );
        let permit = identity
            .begin("direct-render", NativeCallOperationV1::VisualRender)
            .expect("callback marker");
        permit.clear().expect("clear callback marker");
        drop(identity);
        drop(markers);

        let reopened = PluginCallGuardStoreV1::open(root, Duration::ZERO).expect("reopened");
        let identity = DirectPluginCallGuardV1::from_metadata(
            PluginMetadataV1 {
                plugin_id: PLUGIN_ID,
                primary_interface_id: INTERFACE_ID,
            },
            reopened,
        );
        assert!(!identity.denies_any_direct_callback());
    }

    fn manifest(gpui: bool, fingerprint: Option<&str>, entry_sdk_major: u16) -> PackageManifestV1 {
        PackageManifestV1::parse_json(
            &json!({
                "manifest_version": 1,
                "package": { "id": "example.loader", "version": "1.0.0" },
                "publisher": { "id": "example.publisher", "display_name": "Example Publisher", "contacts": [{ "kind": "email", "value": "support@example.invalid", "purposes": ["support"] }] },
                "sdk": { "bundle_id": "dev.20260802", "target": crate::package_validation::HOST_TARGET_V1, "abi_schema": explorer_extension_api::ABI_SCHEMA_V1.revision(), "gpui": gpui, "ui_abi_fingerprint": fingerprint },
                "rust": [{ "id": "native", "entrypoint": "native/plugin.dll", "root_contract_id": { "namespace": 1_397_030_913, "value": 1 }, "sdk_major": entry_sdk_major }],
                "lua": [], "skins": [], "locales": [], "tools": [], "features": [], "dependencies": [],
                "payloads": [{ "path": "native/plugin.dll", "size": 1, "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", "kind": "rust_dll" }],
                "signature": { "kind": "unsigned" }, "data_version": 1
            })
            .to_string(),
        )
        .expect("valid test manifest")
    }

    static CALLBACK_CALLED: AtomicBool = AtomicBool::new(false);

    struct MarksCallback;

    impl ExtensionRegistrarImplementationV1 for MarksCallback {
        fn create() -> Self {
            Self
        }
        fn register(
            &self,
            _: RegistrarRequestV1,
        ) -> explorer_extension_api::RegistrarOutputResultV1 {
            CALLBACK_CALLED.store(true, Ordering::SeqCst);
            RResult::ROk(RegistrarOutputV1 {
                outcome: RegistrationOutcomeV1::accepted(0),
                contributions: RVec::new(),
            })
        }
    }

    fn root(
        abi_schema: explorer_extension_api::AbiSchemaIdV1,
        ui_abi_fingerprint_sha256: ROption<UiAbiFingerprintV1>,
    ) -> ExtensionRootModuleV1_Ref {
        ExtensionRootModuleV1 {
            abi_schema,
            root_contract_id: ROOT_MODULE_CONTRACT_ID_V1,
            sdk_major: SDK_MAJOR_VERSION_V1,
            reserved: 0,
            metadata: PluginMetadataV1 {
                plugin_id: PLUGIN_ID,
                primary_interface_id: INTERFACE_ID,
            },
            ui_abi_fingerprint_sha256,
            create_registrar: RegistrarFactoryV1::new::<MarksCallback>(),
            descriptor_contract_revision: 1,
        }
        .leak_into_prefix()
    }

    #[test]
    fn gpui_fingerprint_mismatch_is_rejected_before_any_callback() {
        CALLBACK_CALLED.store(false, Ordering::SeqCst);
        let error = ExtensionDllLoaderV1::preflight_manifest(&manifest(
            true,
            Some(&"0".repeat(64)),
            SDK_MAJOR_VERSION_V1,
        ))
        .expect_err("mismatched UI fingerprint must reject");
        assert!(matches!(
            error,
            ExtensionDllLoadErrorV1::GpuiFingerprintMismatch { .. }
        ));
        assert!(!CALLBACK_CALLED.load(Ordering::SeqCst));
    }

    #[test]
    fn entrypoint_sdk_major_preflight_rejects_the_whole_package() {
        let error = ExtensionDllLoaderV1::preflight_manifest(&manifest(
            false,
            None,
            SDK_MAJOR_VERSION_V1 + 1,
        ))
        .expect_err("manifest SDK major mismatch must reject");
        assert!(matches!(
            error,
            ExtensionDllLoadErrorV1::EntrypointSdkMajorMismatch { .. }
        ));
    }
    #[test]
    fn root_schema_failure_never_invokes_the_registrar() {
        CALLBACK_CALLED.store(false, Ordering::SeqCst);
        let result = ExtensionHost::new().validate_root(root(
            explorer_extension_api::AbiSchemaIdV1::new(0x5345, 3),
            ROption::RNone,
        ));
        assert!(matches!(
            result,
            Err(HostRegistrationErrorV1::Incompatible(AbiErrorV1 { .. }))
        ));
        assert!(!CALLBACK_CALLED.load(Ordering::SeqCst));
    }

    #[test]
    fn build_time_host_fingerprint_is_the_approved_artifact() {
        assert_eq!(
            host_ui_abi_fingerprint()
                .expect("artifact is valid")
                .fingerprint
                .len(),
            64
        );
        ExtensionDllLoaderV1::preflight_manifest(&manifest(
            true,
            Some(host_fingerprint()),
            SDK_MAJOR_VERSION_V1,
        ))
        .expect("exact fingerprint must pass preflight");
    }

    #[test]
    fn gpui_binary_tail_must_match_manifest_and_host_before_any_callback() {
        CALLBACK_CALLED.store(false, Ordering::SeqCst);
        let gpui_manifest = manifest(true, Some(host_fingerprint()), SDK_MAJOR_VERSION_V1);

        let missing = ExtensionDllLoaderV1::validate_binary_ui_fingerprint(
            &gpui_manifest,
            "native",
            root(explorer_extension_api::ABI_SCHEMA_V1, ROption::RNone),
        );
        assert!(matches!(
            missing,
            Err(ExtensionDllLoadErrorV1::MissingBinaryUiFingerprint { .. })
        ));

        let mismatched = ExtensionDllLoaderV1::validate_binary_ui_fingerprint(
            &gpui_manifest,
            "native",
            root(
                explorer_extension_api::ABI_SCHEMA_V1,
                ROption::RSome(UiAbiFingerprintV1::new([0; 32])),
            ),
        );
        assert!(matches!(
            mismatched,
            Err(ExtensionDllLoadErrorV1::BinaryUiFingerprintMismatch { .. })
        ));

        let exact = ExtensionDllLoaderV1::validate_binary_ui_fingerprint(
            &gpui_manifest,
            "native",
            root(
                explorer_extension_api::ABI_SCHEMA_V1,
                ROption::RSome(UiAbiFingerprintV1::new(
                    UiAbiFingerprintV1::from_lower_hex(host_fingerprint())
                        .expect("test fingerprint")
                        .bytes(),
                )),
            ),
        );
        assert!(exact.is_ok());
        assert!(!CALLBACK_CALLED.load(Ordering::SeqCst));
    }

    #[test]
    fn data_only_roots_reject_a_binary_ui_tail() {
        let error = ExtensionDllLoaderV1::validate_binary_ui_fingerprint(
            &manifest(false, None, SDK_MAJOR_VERSION_V1),
            "native",
            root(
                explorer_extension_api::ABI_SCHEMA_V1,
                ROption::RSome(UiAbiFingerprintV1::new([7; 32])),
            ),
        )
        .expect_err("data-only root must not report UI ABI bytes");
        assert!(matches!(
            error,
            ExtensionDllLoadErrorV1::UnexpectedBinaryUiFingerprint { .. }
        ));
    }

    #[test]
    fn preflight_rejects_case_insensitive_duplicate_dll_paths() {
        let mut duplicate = manifest(false, None, SDK_MAJOR_VERSION_V1);
        let mut second = duplicate.rust[0].clone();
        second.id = "native-second".to_owned();
        second.entrypoint = "NATIVE/PLUGIN.DLL".to_owned();
        duplicate.rust.push(second);

        let error = ExtensionDllLoaderV1::preflight_manifest(&duplicate)
            .expect_err("case-insensitive duplicate DLL path must reject");
        assert!(matches!(
            error,
            ExtensionDllLoadErrorV1::DuplicateRustEntrypointPath { .. }
        ));
    }

    #[test]
    fn resident_load_state_returns_cached_roots_and_preserves_rejections() {
        let loaded_digest = "loader-resident-cache-test";
        assert!(
            ExtensionDllLoaderV1::begin_resident_load(loaded_digest)
                .expect("fresh digest")
                .is_none()
        );
        let loaded = LoadedPackageRootsV1 {
            package_id: "example.loader".to_owned(),
            package_version: "1.0.0".to_owned(),
            sealed_manifest_digest: loaded_digest.to_owned(),
            roots: Vec::new(),
        };
        ExtensionDllLoaderV1::finish_resident_load(loaded_digest, loaded)
            .expect("cache loaded package");
        let cached = ExtensionDllLoaderV1::resident_cached_load(loaded_digest)
            .expect("cached lookup")
            .expect("loaded package cached");
        assert_eq!(cached.sealed_manifest_digest(), loaded_digest);

        let rejected_digest = "loader-resident-rejected-test";
        assert!(
            ExtensionDllLoaderV1::reject_after_guard_failure(rejected_digest)
                .expect("record rejected generation")
                .is_none()
        );
        assert!(matches!(
            ExtensionDllLoaderV1::resident_cached_load(rejected_digest),
            Err(ExtensionDllLoadErrorV1::PreviouslyRejected { .. })
        ));
    }

    #[test]
    fn concurrent_same_generation_has_one_owner_and_other_callers_fail_closed() {
        let digest = "loader-resident-concurrent-attempt-test";
        let start = Arc::new(Barrier::new(2));
        let first_start = Arc::clone(&start);
        let first = thread::spawn(move || {
            first_start.wait();
            ExtensionDllLoaderV1::begin_resident_load(digest)
        });
        let second_start = Arc::clone(&start);
        let second = thread::spawn(move || {
            second_start.wait();
            ExtensionDllLoaderV1::begin_resident_load(digest)
        });

        let first = first.join().expect("first loader thread joins");
        let second = second.join().expect("second loader thread joins");
        let results = [first, second];
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(result, Ok(None)))
                .count(),
            1
        );
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(
                    result,
                    Err(ExtensionDllLoadErrorV1::AlreadyAttempted { .. })
                ))
                .count(),
            1
        );
    }
}
