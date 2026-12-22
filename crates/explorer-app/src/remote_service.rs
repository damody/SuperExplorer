//! App-owned routing for ADB/SFTP navigation and cross-filesystem transfers.

use std::{
    collections::HashSet,
    hash::{Hash as _, Hasher as _},
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{Receiver, SyncSender, TryRecvError, TrySendError},
    },
};

use explorer_model::{
    ClipboardMode, ClipboardState, DataTransferRequest, ExplorerCommand, ExplorerEvent,
    ExplorerService, ExplorerServiceError, FileEntry, FileEntryMetadata, FileOperationKind,
    ItemDescriptor, LocationDescriptor, LocationMetadata, NamespaceCapabilities,
    OperationItemOutcome, OperationItemResult, OperationProgress, OperationTerminal,
    TransferEffects, TransferProgressPhase,
};
use explorer_remote::{
    RemoteEntry, RemoteEntryKind, RemoteMetadata, RemoteProvider, RemoteProviderRegistry,
    TransferEngine, TransferMode, TransferResult,
};

fn log_remote_clipboard_failure(detail: &str) {
    tracing::error!(detail, "remote clipboard staging failed");
    explorer_common::record_process_error_message(
        explorer_common::ErrorSeverity::Error,
        "remote",
        "clipboard_stage",
        detail,
        Some(file!()),
    );
}

fn log_remote_clipboard_progress(detail: &str) {
    explorer_common::record_process_error_message(
        explorer_common::ErrorSeverity::Warning,
        "remote",
        "clipboard_stage",
        detail,
        Some(file!()),
    );
}

fn remote_type_display(name: &str, kind: RemoteEntryKind) -> String {
    match kind {
        RemoteEntryKind::File => explorer_model::classify_remote_file_name(name).type_label,
        RemoteEntryKind::FileSymlink => {
            format!(
                "{} link",
                explorer_model::classify_remote_file_name(name).type_label
            )
        }
        RemoteEntryKind::Directory
        | RemoteEntryKind::DirectorySymlink
        | RemoteEntryKind::BrokenSymlink
        | RemoteEntryKind::CircularSymlink => kind.type_display().to_owned(),
    }
}

fn arm_request_deadline(context: &explorer_model::RequestContext) {
    let Some(remaining) = context.deadline.remaining_at(std::time::Instant::now()) else {
        return;
    };
    if remaining.is_zero() {
        context.cancellation.cancel();
        return;
    }
    let cancellation = context.cancellation.clone();
    std::thread::spawn(move || {
        std::thread::park_timeout(remaining);
        cancellation.cancel();
    });
}

/// Converts remote Unix seconds into the Windows FILETIME tick sort key the file view expects.
fn remote_unix_seconds_filetime_ticks(seconds: u64) -> Option<u64> {
    seconds.checked_add(11_644_473_600)?.checked_mul(10_000_000)
}

fn format_remote_unix_time(seconds: u64) -> String {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%Y/%m/%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn remote_file_entry(entry: RemoteEntry) -> Option<FileEntry> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    entry.location.hash(&mut hasher);
    let type_display = remote_type_display(&entry.name, entry.kind);
    Some(FileEntry {
        id: explorer_model::ShellItemId::from_provider_bytes(hasher.finish().to_le_bytes())?,
        display_name: entry.name,
        location: entry.location,
        is_container: entry.kind.is_container(),
        metadata: FileEntryMetadata {
            modified_display: entry.modified_unix_seconds.map(format_remote_unix_time),
            modified_sort_key: entry
                .modified_unix_seconds
                .and_then(remote_unix_seconds_filetime_ticks),
            size_bytes: entry.size,
            unix_mode: entry.unix_mode,
            type_display: Some(type_display),
            namespace_capabilities: NamespaceCapabilities::from_public_bits(
                NamespaceCapabilities::OPEN
                    | NamespaceCapabilities::COPY
                    | NamespaceCapabilities::RENAME
                    | NamespaceCapabilities::DELETE,
            ),
            ..FileEntryMetadata::default()
        },
    })
}

fn remote_metadata_file_entry(metadata: RemoteMetadata) -> Option<FileEntry> {
    let display_name = match &metadata.location {
        LocationDescriptor::Virtual(remote) => remote
            .components
            .last()
            .cloned()
            .or_else(|| remote.public_authority.clone())
            .unwrap_or_else(|| "/".to_owned()),
        _ => return None,
    };
    let type_display = remote_type_display(&display_name, metadata.kind);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    metadata.location.hash(&mut hasher);
    Some(FileEntry {
        id: explorer_model::ShellItemId::from_provider_bytes(hasher.finish().to_le_bytes())?,
        display_name,
        location: metadata.location,
        is_container: metadata.kind.is_container(),
        metadata: FileEntryMetadata {
            modified_display: metadata.modified_unix_seconds.map(format_remote_unix_time),
            modified_sort_key: metadata
                .modified_unix_seconds
                .and_then(remote_unix_seconds_filetime_ticks),
            size_bytes: metadata.size,
            unix_mode: metadata.unix_mode,
            type_display: Some(type_display),
            namespace_capabilities: NamespaceCapabilities::from_public_bits(
                NamespaceCapabilities::OPEN | NamespaceCapabilities::PROPERTIES,
            ),
            ..FileEntryMetadata::default()
        },
    })
}

fn remote_child_container(entry: RemoteEntry) -> Option<explorer_model::BreadcrumbMenuItem> {
    entry
        .kind
        .is_container()
        .then_some(explorer_model::BreadcrumbMenuItem {
            display_name: entry.name,
            location: entry.location,
        })
}

pub struct ConfiguredRemoteRuntime {
    pub providers: Arc<RemoteProviderRegistry>,
    sftp: Option<Arc<explorer_remote::SftpProvider>>,
    ftp: Option<Arc<explorer_remote::FtpProvider>>,
    gdrive: Option<Arc<explorer_remote::GdriveProvider>>,
}

pub fn configured_remote_runtime() -> Arc<ConfiguredRemoteRuntime> {
    let mut registry = RemoteProviderRegistry::default();
    let mut sftp_runtime = None;
    let mut ftp_runtime = None;
    let mut gdrive_runtime = None;

    if let Ok(client) = explorer_remote::AdbClient::discover() {
        let provider = Arc::new(explorer_remote::AdbProvider::new(client));
        if let Ok(devices) = provider.client_devices() {
            for device in devices
                .into_iter()
                .filter(|device| device.state == explorer_remote::AdbDeviceState::Device)
            {
                let identity = explorer_model::remote_container_identity(
                    explorer_model::RemoteProviderKind::Adb,
                    &device.serial,
                );
                let _ = provider.register_device(identity, device.serial);
            }
        }
        let _ = registry.register(provider);
    }

    if let Ok(provider) = explorer_remote::SftpProvider::new() {
        let provider = Arc::new(provider);
        for profile in load_sftp_profiles() {
            if let Ok(Some(password)) =
                crate::credentials::load_windows_credential(&profile.credential_target())
            {
                let _ = provider.register_profile(profile, password);
            }
        }
        let _ = registry.register(provider.clone());
        sftp_runtime = Some(provider);
    }

    if let Ok(provider) = explorer_remote::FtpProvider::new() {
        let provider = Arc::new(provider);
        for profile in load_ftp_profiles() {
            let password = if profile.auth_kind == explorer_model::FtpAuthKind::Anonymous {
                None
            } else {
                crate::credentials::load_windows_credential(&profile.credential_target())
                    .ok()
                    .flatten()
            };
            if profile.auth_kind == explorer_model::FtpAuthKind::Anonymous || password.is_some() {
                let _ = provider.register_profile(profile, password);
            }
        }
        let _ = registry.register(provider.clone());
        ftp_runtime = Some(provider);
    }

    if let Ok(provider) = explorer_remote::GdriveProvider::new() {
        let provider = Arc::new(provider);
        for profile in load_gdrive_profiles() {
            if let Ok(Some(refresh_token)) =
                crate::credentials::load_windows_credential(&profile.credential_target())
            {
                let _ = provider.register_profile(profile, refresh_token);
            }
        }
        let _ = registry.register(provider.clone());
        gdrive_runtime = Some(provider);
    }

    Arc::new(ConfiguredRemoteRuntime {
        providers: Arc::new(registry),
        sftp: sftp_runtime,
        ftp: ftp_runtime,
        gdrive: gdrive_runtime,
    })
}

impl ConfiguredRemoteRuntime {
    pub fn create_symlink(
        &self,
        parent: LocationDescriptor,
        name: String,
        target: String,
        cancellation: explorer_model::CancellationToken,
    ) -> Result<FileEntry, String> {
        let LocationDescriptor::Virtual(parent_remote) = &parent else {
            return Err("Remote folder is invalid.".to_owned());
        };
        let mut destination = parent_remote.clone();
        destination.components.push(name);
        destination.entry_id = None;
        let destination_location = LocationDescriptor::Virtual(destination.clone());
        self.providers
            .resolve(&parent)
            .and_then(|provider| provider.create_symlink(&destination, &target, &cancellation))
            .map_err(|error| error.to_string())?;
        let metadata = self
            .providers
            .resolve(&destination_location)
            .and_then(|provider| provider.metadata(&destination, &cancellation))
            .map_err(|error| error.to_string())?;
        remote_metadata_file_entry(metadata)
            .ok_or_else(|| "The created remote link has no stable identity.".to_owned())
    }

    pub fn metadata(
        &self,
        location: LocationDescriptor,
        cancellation: explorer_model::CancellationToken,
    ) -> Result<FileEntry, String> {
        let LocationDescriptor::Virtual(remote) = &location else {
            return Err("Remote folder is invalid.".to_owned());
        };
        let metadata = self
            .providers
            .resolve(&location)
            .and_then(|provider| provider.metadata(remote, &cancellation))
            .map_err(|error| error.to_string())?;
        remote_metadata_file_entry(metadata)
            .ok_or_else(|| "Remote folder metadata has no stable identity.".to_owned())
    }

    pub fn login_address(&self, input: &str) -> Result<Option<LocationDescriptor>, String> {
        let parsed =
            explorer_model::SftpAddressInput::parse(input).map_err(|error| error.to_string())?;
        let host = parsed.address.authority.clone();
        let saved = load_sftp_profiles()
            .into_iter()
            .find(|profile| profile.host == host);
        if let Some(profile) = saved.as_ref()
            && profile.host_key_fingerprint.is_some()
            && crate::credentials::load_windows_credential(&profile.credential_target())
                .ok()
                .flatten()
                .is_some()
        {
            return parsed
                .address
                .to_location(profile.container_identity, 1)
                .map(Some)
                .map_err(|error| error.to_string());
        }
        let suggested_user = parsed
            .username_hint
            .or_else(|| saved.as_ref().map(|profile| profile.username.clone()))
            .unwrap_or_default();
        let Some((username, password)) = prompt_sftp_login(&host, &suggested_user)? else {
            return Ok(None);
        };
        let provider = self
            .sftp
            .as_ref()
            .ok_or_else(|| "SFTP runtime is unavailable.".to_owned())?;
        let fingerprint = provider
            .probe_host_key(&host, 22)
            .map_err(|_| "Unable to read the SFTP server host key.".to_owned())?;
        if saved
            .as_ref()
            .and_then(|profile| profile.host_key_fingerprint.as_ref())
            .is_some_and(|expected| expected != &fingerprint)
        {
            return Err("The SFTP server host key changed; login was blocked.".to_owned());
        }
        let identity = saved.as_ref().map_or_else(
            || {
                explorer_model::remote_container_identity(
                    explorer_model::RemoteProviderKind::Sftp,
                    &host,
                )
            },
            |profile| profile.container_identity,
        );
        let mut profile = explorer_model::SftpProfile::new(host.clone(), 22, username, identity)
            .map_err(|error| error.to_string())?;
        profile.host_key_fingerprint = Some(fingerprint);
        provider
            .register_profile(profile.clone(), password.clone())
            .map_err(|_| "SFTP login information is invalid.".to_owned())?;
        let location = parsed
            .address
            .to_location(identity, 1)
            .map_err(|error| error.to_string())?;
        let LocationDescriptor::Virtual(remote) = &location else {
            return Err("SFTP address is invalid.".to_owned());
        };
        if provider
            .list(remote, &explorer_model::CancellationToken::new())
            .is_err()
        {
            provider.remove_profile(identity);
            if let Some(previous) = saved
                && let Ok(Some(previous_password)) =
                    crate::credentials::load_windows_credential(&previous.credential_target())
            {
                let _ = provider.register_profile(previous, previous_password);
            }
            return Err("SFTP authentication failed.".to_owned());
        }
        crate::credentials::store_windows_credential(&profile.credential_target(), password)
            .map_err(|_| "Unable to save the SFTP credential.".to_owned())?;
        if let Err(error) = persist_sftp_profile(profile.clone()) {
            let _ =
                crate::credentials::remove_windows_credential(&profile.credential_target());
            return Err(error);
        }
        explorer_ui::navigation_pane::configure_sftp_navigation_profiles(
            configured_sftp_navigation_profiles(),
        );
        Ok(Some(location))
    }

    pub fn login_ftp_address(&self, input: &str) -> Result<Option<LocationDescriptor>, String> {
        let parsed =
            explorer_model::FtpAddressInput::parse(input).map_err(|error| error.to_string())?;
        let host = parsed.address.authority.clone();
        let saved = load_ftp_profiles()
            .into_iter()
            .find(|profile| profile.host == host);
        if let Some(profile) = saved.as_ref()
            && (profile.auth_kind == explorer_model::FtpAuthKind::Anonymous
                || crate::credentials::load_windows_credential(&profile.credential_target())
                    .ok()
                    .flatten()
                    .is_some())
        {
            return parsed
                .address
                .to_location(profile.container_identity, 1)
                .map(Some)
                .map_err(|error| error.to_string());
        }
        let suggested_user = parsed
            .username_hint
            .or_else(|| saved.as_ref().map(|profile| profile.username.clone()))
            .unwrap_or_default();
        let (username, password) = if suggested_user.eq_ignore_ascii_case("anonymous") {
            ("anonymous".to_owned(), "ftp@localhost".to_owned())
        } else {
            let warning = {
                let catalog = crate::locale::live_catalog();
                let mut args = explorer_i18n::FluentArgs::new();
                args.set("host", host.clone());
                if saved.as_ref().is_none_or(|profile| {
                    profile.security_mode == explorer_model::FtpSecurityMode::Plain
                }) {
                    catalog.t_args("ftp-sign-in-unencrypted", &args)
                } else {
                    catalog.t_args("ftp-sign-in", &args)
                }
            };
            match prompt_ftp_login(&host, &suggested_user, &warning)? {
                Some(values) => values,
                None => return Ok(None),
            }
        };
        let provider = self
            .ftp
            .as_ref()
            .ok_or_else(|| "FTP runtime is unavailable.".to_owned())?;
        let identity = saved.as_ref().map_or_else(
            || {
                explorer_model::remote_container_identity(
                    explorer_model::RemoteProviderKind::Ftp,
                    &host,
                )
            },
            |profile| profile.container_identity,
        );
        let anonymous = username.eq_ignore_ascii_case("anonymous");
        let mut profile = explorer_model::FtpProfile::new(
            host.clone(),
            21,
            if anonymous {
                "anonymous".to_owned()
            } else {
                username
            },
            identity,
        )
        .map_err(|error| error.to_string())?;
        profile.auth_kind = if anonymous {
            explorer_model::FtpAuthKind::Anonymous
        } else {
            explorer_model::FtpAuthKind::Password
        };
        profile.plain_warning_acknowledged = true;
        let stored_password = (!anonymous).then_some(password);
        provider
            .register_profile(profile.clone(), stored_password.clone())
            .map_err(|_| "FTP login information is invalid.".to_owned())?;
        let location = parsed
            .address
            .to_location(identity, 1)
            .map_err(|error| error.to_string())?;
        let LocationDescriptor::Virtual(remote) = &location else {
            return Err("FTP address is invalid.".to_owned());
        };
        if let Err(error) = provider.list(remote, &explorer_model::CancellationToken::new()) {
            provider.remove_profile(identity);
            let detail = error.to_string();
            if detail.to_ascii_lowercase().contains("authentication") {
                return Err("FTP authentication failed.".to_owned());
            }
            return Err(format!("FTP login succeeded, but listing failed: {detail}"));
        }
        if let Some(password) = stored_password {
            crate::credentials::store_windows_credential(
                &profile.credential_target(),
                password,
            )
            .map_err(|_| "Unable to save the FTP credential.".to_owned())?;
        }
        if let Err(error) = persist_ftp_profile(profile.clone()) {
            if profile.auth_kind == explorer_model::FtpAuthKind::Password {
                let _ = crate::credentials::remove_windows_credential(
                    &profile.credential_target(),
                );
            }
            return Err(error);
        }
        explorer_ui::navigation_pane::configure_ftp_navigation_profiles(
            configured_ftp_navigation_profiles(),
        );
        Ok(Some(location))
    }

    pub fn login_gdrive_address(&self, input: &str) -> Result<Option<LocationDescriptor>, String> {
        let trimmed = input.trim();
        if trimmed.eq_ignore_ascii_case(explorer_model::GDRIVE_CONNECT_LOCATION)
            || trimmed.eq_ignore_ascii_case("gdrive://")
            || trimmed.eq_ignore_ascii_case("gdrive:///")
        {
            return self.connect_google_drive(None);
        }
        let parsed =
            explorer_model::RemoteAddress::parse(trimmed).map_err(|error| error.to_string())?;
        if parsed.provider != explorer_model::RemoteProviderKind::Gdrive {
            return Err("Google Drive address is invalid.".to_owned());
        }
        let email = parsed.authority.clone();
        let saved = load_gdrive_profiles()
            .into_iter()
            .find(|profile| profile.alias.eq_ignore_ascii_case(&email));
        if let Some(profile) = saved.as_ref()
            && crate::credentials::load_windows_credential(&profile.credential_target())
                .ok()
                .flatten()
                .is_some()
        {
            if let Some(provider) = &self.gdrive
                && let Ok(Some(token)) =
                    crate::credentials::load_windows_credential(&profile.credential_target())
            {
                let _ = provider.register_profile(profile.clone(), token);
            }
            return parsed
                .to_location(profile.container_identity, 1)
                .map(Some)
                .map_err(|error| error.to_string());
        }
        let connected = self.connect_google_drive(Some(&email))?;
        let Some(connected) = connected else {
            return Ok(None);
        };
        if let Some(profile) = saved
            .as_ref()
            .filter(|profile| profile.alias.eq_ignore_ascii_case(&email))
        {
            return parsed
                .to_location(profile.container_identity, 1)
                .map(Some)
                .map_err(|error| error.to_string());
        }
        Ok(Some(connected))
    }

    pub fn connect_google_drive(
        &self,
        login_hint: Option<&str>,
    ) -> Result<Option<LocationDescriptor>, String> {
        let provider = self
            .gdrive
            .as_ref()
            .ok_or_else(|| "Google Drive runtime is unavailable.".to_owned())?;
        let (profile, refresh_token) = provider
            .connect_account(login_hint)
            .map_err(|error| error.to_string())?;
        crate::credentials::store_windows_credential(
            &profile.credential_target(),
            refresh_token,
        )
        .map_err(|_| "Unable to save the Google Drive credential.".to_owned())?;
        if let Err(error) = persist_gdrive_profile(profile.clone()) {
            let _ =
                crate::credentials::remove_windows_credential(&profile.credential_target());
            return Err(error);
        }
        explorer_ui::navigation_pane::configure_gdrive_navigation_profiles(
            configured_gdrive_navigation_profiles(),
        );
        explorer_model::RemoteAddress::parse(&format!("gdrive://{}/", profile.alias))
            .map_err(|error| error.to_string())
            .and_then(|address| {
                address
                    .to_location(profile.container_identity, 1)
                    .map(Some)
                    .map_err(|error| error.to_string())
            })
    }
}

pub fn configured_network_navigation_places()
-> Vec<explorer_ui::navigation_pane::NetworkNavigationPlace> {
    let mut places = load_network_places();
    for discovered in discover_windows_network_places() {
        places = explorer_model::remember_network_place(places, discovered);
    }
    let _ = persist_network_places(&places);
    network_navigation_places_from(&places)
}

pub fn remember_resolved_network_location(location: &LocationDescriptor) {
    let Some(incoming) = explorer_model::NetworkPlace::from_location(location) else {
        return;
    };
    let mut places = load_network_places();
    let change = explorer_model::classify_network_place_update(&places, &incoming);
    if change == explorer_model::NetworkPlaceChange::Unchanged {
        return;
    }
    if change.should_persist_unc_session() {
        persist_unc_session_once(&incoming.host, location);
    }
    places = explorer_model::remember_network_place(places, incoming);
    if persist_network_places(&places).is_ok() {
        explorer_ui::navigation_pane::configure_network_navigation_places(
            network_navigation_places_from(&places),
        );
    }
}

fn network_navigation_places_from(
    places: &[explorer_model::NetworkPlace],
) -> Vec<explorer_ui::navigation_pane::NetworkNavigationPlace> {
    places
        .iter()
        .map(
            |place| explorer_ui::navigation_pane::NetworkNavigationPlace {
                host: place.host.clone(),
                label: place.display_label(),
                location: place.location(),
            },
        )
        .collect()
}

fn load_network_places() -> Vec<explorer_model::NetworkPlace> {
    let Some(path) = remote_profiles_path("network-places.json") else {
        return Vec::new();
    };
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn persist_network_places(places: &[explorer_model::NetworkPlace]) -> Result<(), String> {
    let path = remote_profiles_path("network-places.json")
        .ok_or_else(|| "LOCALAPPDATA is unavailable.".to_owned())?;
    write_remote_profiles(&path, places)
}

fn persist_unc_session_once(host: &str, location: &LocationDescriptor) {
    let Some(path) = location.path() else {
        return;
    };
    let key = host.to_ascii_lowercase();
    let mut persisted = UNC_SESSION_PERSISTED
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !persisted.insert(key) {
        return;
    }
    drop(persisted);
    persist_windows_unc_session(path);
}

static UNC_SESSION_PERSISTED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn discover_windows_network_places() -> Vec<explorer_model::NetworkPlace> {
    let mut places = Vec::new();
    for host in windows_remembered_unc_hosts() {
        if let Some(place) = explorer_model::NetworkPlace::from_host(host) {
            places = explorer_model::remember_network_place(places, place);
        }
    }
    places
}

#[cfg(windows)]
fn windows_remembered_unc_hosts() -> Vec<String> {
    let mut hosts = Vec::new();
    hosts.extend(mount_points_unc_hosts());
    hosts.extend(wnet_remembered_unc_hosts());
    hosts.extend(domain_credential_unc_hosts());
    hosts
}

#[cfg(not(windows))]
fn windows_remembered_unc_hosts() -> Vec<String> {
    Vec::new()
}

fn remember_resolved_event(event: &ExplorerEvent) {
    if let ExplorerEvent::LocationResolved { metadata, .. } = event {
        remember_resolved_network_location(&metadata.descriptor);
    }
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "WNetAddConnection2 persists the current SMB session and saved credentials"
)]
fn persist_windows_unc_session(path: &std::path::Path) {
    use windows::{
        Win32::NetworkManagement::WNet::{
            CONNECT_CMD_SAVECRED, CONNECT_UPDATE_PROFILE, NETRESOURCEW, RESOURCETYPE_DISK,
            WNetAddConnection2W,
        },
        core::{PCWSTR, PWSTR},
    };

    let Some(parts) = explorer_model::network_unc_parts(path) else {
        return;
    };
    let remote = if parts.len() >= 2 {
        format!(r"\\{}\{}", parts[0], parts[1])
    } else {
        format!(r"\\{}\", parts[0])
    };
    let mut remote_wide = remote
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let mut resource = NETRESOURCEW {
        dwType: RESOURCETYPE_DISK,
        lpRemoteName: PWSTR(remote_wide.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: `resource` and `remote_wide` stay live for this synchronous WNet call. NULL
    // username/password reuse the current SMB session so Windows can persist it.
    let _ = unsafe {
        WNetAddConnection2W(
            &raw mut resource,
            PCWSTR::null(),
            PCWSTR::null(),
            CONNECT_UPDATE_PROFILE | CONNECT_CMD_SAVECRED,
        )
    };
}

#[cfg(not(windows))]
fn persist_windows_unc_session(_path: &std::path::Path) {}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "MountPoints2 stores previously connected UNC shares as registry key names"
)]
fn mount_points_unc_hosts() -> Vec<String> {
    use windows::{
        Win32::{
            Foundation::ERROR_NO_MORE_ITEMS,
            System::Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
            },
        },
        core::{HSTRING, PCWSTR, PWSTR},
    };

    const MOUNT_POINTS2: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\MountPoints2";
    let path = HSTRING::from(MOUNT_POINTS2);
    let mut key = HKEY::default();
    // SAFETY: `path` is a live NUL-terminated registry path; `key` is a writable out-parameter.
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            Some(0),
            KEY_READ,
            &raw mut key,
        )
    }
    .is_err()
    {
        return Vec::new();
    }
    struct KeyGuard(HKEY);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an opened HKEY owned exclusively by this guard.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
    let guard = KeyGuard(key);
    let mut hosts = Vec::new();
    let mut index = 0_u32;
    loop {
        let mut name_buf = [0_u16; 256];
        let mut name_len = 256_u32;
        // SAFETY: `name_buf`/`name_len` describe a writable UTF-16 buffer for the duration of the call.
        let status = unsafe {
            RegEnumKeyExW(
                guard.0,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &raw mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        index = index.saturating_add(1);
        if status != windows::Win32::Foundation::ERROR_SUCCESS {
            continue;
        }
        let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        if let Some(host) = mount_points2_host(&name) {
            hosts.push(host);
        }
    }
    hosts
}

#[cfg_attr(not(windows), allow(dead_code))]
fn mount_points2_host(key: &str) -> Option<String> {
    let rest = key.strip_prefix("##")?;
    let host = rest.split('#').next()?.replace('#', "");
    let host = host.replace("%5C", r"\").replace("%5c", r"\");
    if host.contains('\\') {
        return None;
    }
    Some(host)
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "WNet remembered connections expose previously mapped or saved UNC paths"
)]
fn wnet_remembered_unc_hosts() -> Vec<String> {
    use windows::Win32::{
        Foundation::{ERROR_SUCCESS, HANDLE},
        NetworkManagement::WNet::{
            NETRESOURCEW, RESOURCE_REMEMBERED, RESOURCETYPE_DISK, RESOURCEUSAGE_NONE,
            WNetCloseEnum, WNetEnumResourceW, WNetOpenEnumW,
        },
    };

    let mut handle = HANDLE::default();
    // SAFETY: enum handle is written only on success and closed below.
    if unsafe {
        WNetOpenEnumW(
            RESOURCE_REMEMBERED,
            RESOURCETYPE_DISK,
            RESOURCEUSAGE_NONE,
            None,
            &raw mut handle,
        )
    } != ERROR_SUCCESS
    {
        return Vec::new();
    }
    struct EnumGuard(HANDLE);
    impl Drop for EnumGuard {
        fn drop(&mut self) {
            // SAFETY: handle is a live WNet enum opened by this function.
            unsafe {
                let _ = WNetCloseEnum(self.0);
            }
        }
    }
    let guard = EnumGuard(handle);
    let mut hosts = Vec::new();
    loop {
        let mut buffer = vec![0_u8; 16 * 1024];
        let mut count = u32::MAX;
        let mut size = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        // SAFETY: buffer/count/size are valid writable storage for this synchronous enum call.
        let status = unsafe {
            WNetEnumResourceW(
                guard.0,
                &raw mut count,
                buffer.as_mut_ptr().cast(),
                &raw mut size,
            )
        };
        if status != ERROR_SUCCESS || count == 0 {
            break;
        }
        let resources = buffer.as_ptr().cast::<NETRESOURCEW>();
        for index in 0..count as usize {
            // SAFETY: WNetEnumResourceW wrote `count` NETRESOURCEW entries into `buffer`.
            let resource = unsafe { *resources.add(index) };
            if resource.lpRemoteName.is_null() {
                continue;
            }
            // SAFETY: lpRemoteName is a WNet-owned NUL-terminated string for this loop body.
            let remote = unsafe { resource.lpRemoteName.to_string().unwrap_or_default() };
            if let Some(place) =
                explorer_model::NetworkPlace::from_unc_path(std::path::Path::new(&remote))
            {
                hosts.push(place.host);
            }
        }
    }
    hosts
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Windows Credential Manager stores remembered SMB host credentials"
)]
fn domain_credential_unc_hosts() -> Vec<String> {
    use windows::{
        Win32::Security::Credentials::{
            CRED_ENUMERATE_ALL_CREDENTIALS, CRED_TYPE_DOMAIN_PASSWORD, CREDENTIALW, CredEnumerateW,
            CredFree,
        },
        core::PCWSTR,
    };

    let mut count = 0_u32;
    let mut credentials: *mut *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: count/credentials are writable out-parameters; successful allocations are freed below.
    if unsafe {
        CredEnumerateW(
            PCWSTR::null(),
            Some(CRED_ENUMERATE_ALL_CREDENTIALS),
            &raw mut count,
            &raw mut credentials,
        )
    }
    .is_err()
        || credentials.is_null()
    {
        return Vec::new();
    }
    struct CredGuard(*mut *mut CREDENTIALW);
    impl Drop for CredGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: pointer was allocated by CredEnumerateW.
                unsafe { CredFree(self.0.cast()) };
            }
        }
    }
    let _guard = CredGuard(credentials);
    let mut hosts = Vec::new();
    for index in 0..count as usize {
        // SAFETY: CredEnumerateW wrote `count` credential pointers.
        let credential = unsafe { *credentials.add(index) };
        if credential.is_null() {
            continue;
        }
        // SAFETY: credential remains live until CredFree.
        let credential = unsafe { &*credential };
        if credential.Type != CRED_TYPE_DOMAIN_PASSWORD || credential.TargetName.is_null() {
            continue;
        }
        // SAFETY: TargetName is a Credential Manager-owned NUL-terminated string.
        let Ok(target) = (unsafe { credential.TargetName.to_string() }) else {
            continue;
        };
        if let Some(host) = domain_credential_host(&target) {
            hosts.push(host);
        }
    }
    hosts
}

#[cfg_attr(not(windows), allow(dead_code))]
fn domain_credential_host(target: &str) -> Option<String> {
    let host = target
        .strip_prefix("Domain:target=")
        .unwrap_or(target)
        .trim();
    if host.is_empty()
        || host.contains(['/', '\\', '@', ':', '*'])
        || host.contains(char::is_whitespace)
        || host.contains("TERMSRV")
        || host.contains("WindowsLive")
        || host.contains("MicrosoftAccount")
    {
        return None;
    }
    Some(host.to_owned())
}

fn persist_sftp_profile(profile: explorer_model::SftpProfile) -> Result<(), String> {
    let local = explorer_common::paths::local_app_data()
        .ok_or_else(|| "LOCALAPPDATA is unavailable.".to_owned())?;
    let directory = std::path::PathBuf::from(local)
        .join("RustGpuiExplorer")
        .join("remote");
    std::fs::create_dir_all(&directory)
        .map_err(|_| "Unable to create the SFTP profile directory.".to_owned())?;
    let path = directory.join("sftp-profiles.json");
    let mut profiles = load_sftp_profiles();
    if let Some(existing) = profiles
        .iter_mut()
        .find(|item| item.host == profile.host && item.port == profile.port)
    {
        *existing = profile;
    } else {
        profiles.push(profile);
    }
    let bytes = serde_json::to_vec_pretty(&profiles)
        .map_err(|_| "Unable to encode the SFTP profile.".to_owned())?;
    let temporary = directory.join("sftp-profiles.json.tmp");
    std::fs::write(&temporary, bytes)
        .map_err(|_| "Unable to write the SFTP profile.".to_owned())?;
    replace_profile_file(&temporary, &path)
}

fn persist_gdrive_profile(profile: explorer_model::GdriveProfile) -> Result<(), String> {
    let local = explorer_common::paths::local_app_data()
        .ok_or_else(|| "LOCALAPPDATA is unavailable.".to_owned())?;
    let directory = std::path::PathBuf::from(local)
        .join("RustGpuiExplorer")
        .join("remote");
    std::fs::create_dir_all(&directory)
        .map_err(|_| "Unable to create the Google Drive profile directory.".to_owned())?;
    let path = directory.join("gdrive-profiles.json");
    let mut profiles = load_gdrive_profiles();
    if let Some(existing) = profiles
        .iter_mut()
        .find(|item| item.alias.eq_ignore_ascii_case(&profile.alias))
    {
        *existing = profile;
    } else {
        profiles.push(profile);
    }
    let bytes = serde_json::to_vec_pretty(&profiles)
        .map_err(|_| "Unable to encode the Google Drive profile.".to_owned())?;
    let temporary = directory.join("gdrive-profiles.json.tmp");
    std::fs::write(&temporary, bytes)
        .map_err(|_| "Unable to write the Google Drive profile.".to_owned())?;
    replace_profile_file(&temporary, &path)
}

fn persist_ftp_profile(profile: explorer_model::FtpProfile) -> Result<(), String> {
    let local = explorer_common::paths::local_app_data()
        .ok_or_else(|| "LOCALAPPDATA is unavailable.".to_owned())?;
    let directory = std::path::PathBuf::from(local)
        .join("RustGpuiExplorer")
        .join("remote");
    std::fs::create_dir_all(&directory)
        .map_err(|_| "Unable to create the FTP profile directory.".to_owned())?;
    let path = directory.join("ftp-profiles.json");
    let mut profiles = load_ftp_profiles();
    if profiles.iter().any(|item| {
        item.host == profile.host
            && item.port == profile.port
            && item.container_identity != profile.container_identity
    }) {
        return Err("FTP host profile is already in use.".to_owned());
    }
    if let Some(existing) = profiles
        .iter_mut()
        .find(|item| item.host == profile.host && item.port == profile.port)
    {
        *existing = profile;
    } else {
        profiles.push(profile);
    }
    let bytes = serde_json::to_vec_pretty(&profiles)
        .map_err(|_| "Unable to encode the FTP profile.".to_owned())?;
    let temporary = directory.join("ftp-profiles.json.tmp");
    std::fs::write(&temporary, bytes).map_err(|_| "Unable to write the FTP profile.".to_owned())?;
    replace_profile_file(&temporary, &path)
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "atomic SFTP profile activation requires declaring and invoking Win32 MoveFileExW"
)]
fn replace_profile_file(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt as _;
    // SAFETY: This declaration matches kernel32's documented MoveFileExW
    // system ABI; callers provide NUL-terminated UTF-16 path buffers.
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }
    let source = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0x1 | 0x8) } == 0 {
        return Err("Unable to activate the SFTP profile.".to_owned());
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_profile_file(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), String> {
    std::fs::rename(source, destination)
        .map_err(|_| "Unable to activate the SFTP profile.".to_owned())
}

#[cfg(windows)]
fn prompt_sftp_login(host: &str, suggested_user: &str) -> Result<Option<(String, String)>, String> {
    prompt_credential_login(
        "SuperExplorer SFTP Login",
        &format!("Sign in to {host}"),
        &format!("SuperExplorer/SFTP/{host}"),
        suggested_user,
    )
}

#[cfg(windows)]
fn prompt_ftp_login(
    _host: &str,
    suggested_user: &str,
    message: &str,
) -> Result<Option<(String, String)>, String> {
    prompt_credential_login(
        "SuperExplorer FTP Login",
        message,
        &format!("SuperExplorer/FTP/{_host}"),
        suggested_user,
    )
}

#[cfg(windows)]
fn prompt_credential_login(
    caption: &str,
    message: &str,
    target: &str,
    suggested_user: &str,
) -> Result<Option<(String, String)>, String> {
    use windows::{
        Win32::{
            Foundation::{ERROR_CANCELLED, ERROR_SUCCESS},
            Security::Credentials::{
                CREDUI_FLAGS_ALWAYS_SHOW_UI, CREDUI_FLAGS_DO_NOT_PERSIST,
                CREDUI_FLAGS_GENERIC_CREDENTIALS, CREDUI_INFOW, CredUIPromptForCredentialsW,
            },
        },
        core::PCWSTR,
    };
    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }
    fn wide_input_buffer(value: &str, max_chars: usize) -> Vec<u16> {
        let mut buffer = value.encode_utf16().take(max_chars).collect::<Vec<_>>();
        buffer.resize(max_chars + 1, 0);
        buffer
    }
    let caption = wide(caption);
    let message = wide(message);
    let target = wide(target);
    let info = CREDUI_INFOW {
        cbSize: size_of::<CREDUI_INFOW>() as u32,
        pszMessageText: PCWSTR(message.as_ptr()),
        pszCaptionText: PCWSTR(caption.as_ptr()),
        ..Default::default()
    };
    // wincred.h defines these limits without the terminating NUL:
    // CREDUI_MAX_USERNAME_LENGTH = 513 and CREDUI_MAX_PASSWORD_LENGTH = 256.
    // Passing a larger password buffer trips the Universal CRT invalid-parameter
    // handler and terminates the process with 0xc0000409 instead of returning an
    // error from CredUIPromptForCredentialsW.
    let mut username = wide_input_buffer(suggested_user, 513);
    let mut password = vec![0_u16; 257];
    // SAFETY: The descriptor and target buffers remain live and NUL-terminated,
    // and the mutable username/password buffers retain their full capacity for
    // the duration of this synchronous credential dialog call.
    #[expect(
        unsafe_code,
        reason = "the Windows SFTP credential dialog uses raw UTF-16 buffer pointers"
    )]
    let result = unsafe {
        CredUIPromptForCredentialsW(
            Some(&raw const info),
            PCWSTR(target.as_ptr()),
            None,
            0,
            &mut username,
            &mut password,
            None,
            CREDUI_FLAGS_ALWAYS_SHOW_UI
                | CREDUI_FLAGS_DO_NOT_PERSIST
                | CREDUI_FLAGS_GENERIC_CREDENTIALS,
        )
    };
    if result == ERROR_CANCELLED {
        password.fill(0);
        return Ok(None);
    }
    if result != ERROR_SUCCESS {
        password.fill(0);
        return Err("Unable to open the SFTP login page.".to_owned());
    }
    let decode = |value: &[u16]| {
        String::from_utf16_lossy(
            &value[..value
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(value.len())],
        )
    };
    let username_value = decode(&username);
    let password_value = decode(&password);
    password.fill(0);
    std::hint::black_box(&mut password);
    if username_value.is_empty() || password_value.is_empty() {
        return Err("Username and password are required.".to_owned());
    }
    Ok(Some((username_value, password_value)))
}

#[cfg(not(windows))]
fn prompt_sftp_login(host: &str, suggested_user: &str) -> Result<Option<(String, String)>, String> {
    linux_login::prompt(
        "SuperExplorer SFTP Login",
        &format!("Sign in to {host}"),
        suggested_user,
    )
}

#[cfg(not(windows))]
fn prompt_ftp_login(
    _host: &str,
    suggested_user: &str,
    message: &str,
) -> Result<Option<(String, String)>, String> {
    linux_login::prompt("SuperExplorer FTP Login", message, suggested_user)
}

/// Desktop login prompt standing in for `CredUIPromptForCredentialsW`: `zenity` (GNOME and most
/// desktops) or `kdialog` (KDE). The password travels over the dialog's stdout pipe only and is
/// never put on a command line.
#[cfg(not(windows))]
mod linux_login {
    use std::process::{Command, Stdio};

    /// Separates the two `zenity --forms` fields; cannot appear in typed text.
    const SEPARATOR: char = '\u{1f}';

    pub(super) fn prompt(
        caption: &str,
        message: &str,
        suggested_user: &str,
    ) -> Result<Option<(String, String)>, String> {
        let result = if let Some(output) = zenity(caption, message, suggested_user) {
            output
        } else if let Some(output) = kdialog(caption, message, suggested_user) {
            output
        } else {
            return Err(
                "No login dialog is available. Install zenity (or kdialog on KDE).".to_owned(),
            );
        };
        let Some((username, password)) = result else {
            return Ok(None);
        };
        resolve_login(&username, password, suggested_user).map(Some)
    }

    /// A blank user name means the suggested one (the address's `user@` or the saved profile).
    pub(super) fn resolve_login(
        username: &str,
        password: String,
        suggested_user: &str,
    ) -> Result<(String, String), String> {
        let username = if username.trim().is_empty() {
            suggested_user.trim().to_owned()
        } else {
            username.trim().to_owned()
        };
        if username.is_empty() || password.is_empty() {
            return Err("Username and password are required.".to_owned());
        }
        Ok((username, password))
    }

    /// `zenity --forms` prints every field, empty ones included, joined by [`SEPARATOR`].
    pub(super) fn parse_forms_output(text: &str) -> Option<(String, String)> {
        text.trim_end_matches('\n')
            .split_once(SEPARATOR)
            .map(|(user, password)| (user.to_owned(), password.to_owned()))
    }

    /// `None`: tool missing. `Some(None)`: the user cancelled.
    #[allow(clippy::option_option, reason = "distinguishes a missing tool from a cancel")]
    fn zenity(
        caption: &str,
        message: &str,
        suggested_user: &str,
    ) -> Option<Option<(String, String)>> {
        let text = if suggested_user.is_empty() {
            message.to_owned()
        } else {
            format!("{message}\n(empty user name: {suggested_user})")
        };
        let output = Command::new("zenity")
            .args(["--forms", "--title", caption, "--text", &text])
            .args(["--add-entry", "User name", "--add-password", "Password"])
            .arg(format!("--separator={SEPARATOR}"))
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return Some(None);
        }
        let text = String::from_utf8(output.stdout).ok()?;
        Some(parse_forms_output(&text))
    }

    #[allow(clippy::option_option, reason = "distinguishes a missing tool from a cancel")]
    fn kdialog(
        caption: &str,
        message: &str,
        suggested_user: &str,
    ) -> Option<Option<(String, String)>> {
        let ask = |arguments: &[&str]| {
            Command::new("kdialog")
                .args(arguments)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
        };
        let user = ask(&["--title", caption, "--inputbox", message, suggested_user]).ok()?;
        if !user.status.success() {
            return Some(None);
        }
        let password = ask(&["--title", caption, "--password", message]).ok()?;
        if !password.status.success() {
            return Some(None);
        }
        Some(Some((
            String::from_utf8_lossy(&user.stdout).trim_end().to_owned(),
            String::from_utf8_lossy(&password.stdout)
                .trim_end_matches('\n')
                .to_owned(),
        )))
    }
}

/// Returns true when a `WNetAddConnection2W` result means the supplied credentials were rejected
/// (as opposed to an unreachable host or another unrelated failure).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const fn network_login_rejected_credentials(code: u32) -> bool {
    // ERROR_ACCESS_DENIED, ERROR_INVALID_PASSWORD, ERROR_LOGON_FAILURE,
    // ERROR_ACCOUNT_RESTRICTION, ERROR_BAD_USERNAME, ERROR_LOGON_TYPE_NOT_GRANTED.
    matches!(code, 5 | 86 | 1326 | 1327 | 2202 | 1385)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn network_login_connection_remote(host: &str, remote: &str) -> String {
    // A server root is enumerable, but WNet needs a share to establish its SMB session.
    if remote
        .trim_end_matches('\\')
        .eq_ignore_ascii_case(&format!(r"\\{host}"))
    {
        format!(r"\\{host}\IPC$")
    } else {
        remote.to_owned()
    }
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "CredUIPromptForCredentialsW and WNetAddConnection2W use raw UTF-16 buffers"
)]
pub(crate) fn prompt_network_login(
    host: &str,
    remote: &str,
    message: &str,
) -> Result<bool, String> {
    use windows::{
        Win32::{
            Foundation::{ERROR_CANCELLED, ERROR_SUCCESS},
            NetworkManagement::WNet::{
                CONNECT_CMD_SAVECRED, CONNECT_UPDATE_PROFILE, NETRESOURCEW, RESOURCETYPE_ANY,
                WNetAddConnection2W, WNetCancelConnection2W,
            },
            Security::Credentials::{
                CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_DOMAIN_PASSWORD, CREDENTIALW,
                CREDUI_FLAGS_ALWAYS_SHOW_UI, CREDUI_FLAGS_DO_NOT_PERSIST,
                CREDUI_FLAGS_INCORRECT_PASSWORD, CREDUI_INFOW, CredUIPromptForCredentialsW,
                CredWriteW,
            },
        },
        core::{PCWSTR, PWSTR},
    };
    const ERROR_SESSION_CREDENTIAL_CONFLICT: u32 = 1219;

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }
    fn decode(value: &[u16]) -> String {
        let end = value
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(value.len());
        String::from_utf16_lossy(&value[..end])
    }
    // Persist the accepted network logon secret so the SMB redirector can reuse it later. The
    // `Domain:target=` prefix is the canonical "Windows Credential" form for a server.
    fn store_credential(host: &str, username: &str, password: &str) {
        let mut target = wide(&format!("Domain:target={host}"));
        let mut user = wide(username);
        let mut blob = password
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<u8>>();
        let credential = CREDENTIALW {
            Type: CRED_TYPE_DOMAIN_PASSWORD,
            TargetName: PWSTR(target.as_mut_ptr()),
            CredentialBlobSize: u32::try_from(blob.len()).unwrap_or(0),
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: every pointer references a live buffer for this synchronous CredWriteW call.
        let _ = unsafe { CredWriteW(&raw const credential, 0) };
        blob.fill(0);
        std::hint::black_box(&mut blob);
    }
    fn connect(remote_wide: &mut [u16], username: &[u16], password: &[u16]) -> u32 {
        let mut resource = NETRESOURCEW {
            dwType: RESOURCETYPE_ANY,
            lpRemoteName: PWSTR(remote_wide.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: `resource`, `remote_wide`, `username`, and `password` stay live for this
        // synchronous WNet call.
        unsafe {
            WNetAddConnection2W(
                &raw mut resource,
                PCWSTR(password.as_ptr()),
                PCWSTR(username.as_ptr()),
                CONNECT_UPDATE_PROFILE | CONNECT_CMD_SAVECRED,
            )
        }
        .0
    }

    let caption = wide("SuperExplorer Network Sign-in");
    let message = wide(message);
    // `Domain:target=` makes Windows treat the saved secret as a network logon credential that the
    // SMB redirector can reuse for this server.
    let target = wide(&format!("Domain:target={host}"));
    let info = CREDUI_INFOW {
        cbSize: size_of::<CREDUI_INFOW>() as u32,
        pszMessageText: PCWSTR(message.as_ptr()),
        pszCaptionText: PCWSTR(caption.as_ptr()),
        ..Default::default()
    };
    let connection_remote = network_login_connection_remote(host, remote);
    let mut remote_wide = wide(&connection_remote);
    let mut incorrect = false;
    loop {
        // wincred.h limits exclude the terminating NUL: username 513, password 256.
        let mut username = vec![0_u16; 514];
        let mut password = vec![0_u16; 257];
        let mut flags = CREDUI_FLAGS_ALWAYS_SHOW_UI | CREDUI_FLAGS_DO_NOT_PERSIST;
        if incorrect {
            flags |= CREDUI_FLAGS_INCORRECT_PASSWORD;
        }
        // SAFETY: the descriptor and target buffers stay live and NUL-terminated, and the mutable
        // credential buffers retain their full capacity for the synchronous dialog call.
        let result = unsafe {
            CredUIPromptForCredentialsW(
                Some(&raw const info),
                PCWSTR(target.as_ptr()),
                None,
                0,
                &mut username,
                &mut password,
                None,
                flags,
            )
        };
        if result == ERROR_CANCELLED {
            password.fill(0);
            std::hint::black_box(&mut password);
            return Ok(false);
        }
        if result != ERROR_SUCCESS {
            password.fill(0);
            std::hint::black_box(&mut password);
            return Err("Unable to open the network sign-in dialog.".to_owned());
        }
        let username_value = decode(&username);
        let password_value = decode(&password);
        username.fill(0);
        password.fill(0);
        std::hint::black_box(&mut username);
        std::hint::black_box(&mut password);
        if username_value.is_empty() || password_value.is_empty() {
            incorrect = true;
            continue;
        }
        let username_wide = wide(&username_value);
        let mut password_wide = wide(&password_value);
        let mut code = connect(&mut remote_wide, &username_wide, &password_wide);
        if code == ERROR_SESSION_CREDENTIAL_CONFLICT {
            // An existing session for this server used different credentials. Drop it once and
            // reconnect with the freshly supplied ones.
            // SAFETY: `remote_wide` stays live and NUL-terminated for this synchronous call.
            let _ = unsafe {
                WNetCancelConnection2W(PCWSTR(remote_wide.as_ptr()), CONNECT_UPDATE_PROFILE, true)
            }
            .0;
            code = connect(&mut remote_wide, &username_wide, &password_wide);
        }
        if code == 0 {
            store_credential(host, &username_value, &password_value);
            password_wide.fill(0);
            std::hint::black_box(&mut password_wide);
            return Ok(true);
        }
        password_wide.fill(0);
        std::hint::black_box(&mut password_wide);
        if network_login_rejected_credentials(code) {
            incorrect = true;
            continue;
        }
        return Err(format!("Windows 無法建立網路連線（錯誤代碼 {code}）。"));
    }
}

#[cfg(not(windows))]
pub(crate) fn prompt_network_login(_: &str, _: &str, _: &str) -> Result<bool, String> {
    Err("Network sign-in is available only on Windows.".to_owned())
}

pub fn discover_adb_navigation_devices() -> Vec<explorer_ui::navigation_pane::AdbNavigationDevice> {
    let Ok(client) = explorer_remote::AdbClient::discover() else {
        return Vec::new();
    };
    let Ok(devices) = client.devices() else {
        return Vec::new();
    };
    devices
        .into_iter()
        .map(|device| {
            let available = device.state == explorer_remote::AdbDeviceState::Device;
            let base = device
                .model
                .unwrap_or_else(|| device.reported_serial.clone());
            let label = if base == device.reported_serial {
                base
            } else {
                format!("{base} ({})", device.reported_serial)
            };
            let state = match device.state {
                explorer_remote::AdbDeviceState::Device => {
                    explorer_ui::navigation_pane::AdbNavigationState::Ready
                }
                explorer_remote::AdbDeviceState::Offline => {
                    explorer_ui::navigation_pane::AdbNavigationState::Offline
                }
                explorer_remote::AdbDeviceState::Unauthorized => {
                    explorer_ui::navigation_pane::AdbNavigationState::Unauthorized
                }
                explorer_remote::AdbDeviceState::Other => {
                    explorer_ui::navigation_pane::AdbNavigationState::Unavailable
                }
            };
            explorer_ui::navigation_pane::AdbNavigationDevice {
                serial: device.serial,
                label,
                available,
                state,
            }
        })
        .collect()
}

pub fn configured_ftp_navigation_profiles()
-> Vec<explorer_ui::navigation_pane::FtpNavigationProfile> {
    load_ftp_profiles()
        .into_iter()
        .map(|profile| {
            let available = profile.auth_kind == explorer_model::FtpAuthKind::Anonymous
                || crate::credentials::load_windows_credential(&profile.credential_target())
                    .ok()
                    .flatten()
                    .is_some();
            explorer_ui::navigation_pane::FtpNavigationProfile {
                alias: profile.public_identity().to_owned(),
                label: profile.public_identity().to_owned(),
                container_identity: profile.container_identity,
                available,
                encrypted: profile.security_mode != explorer_model::FtpSecurityMode::Plain,
            }
        })
        .collect()
}

pub fn configured_gdrive_navigation_profiles()
-> Vec<explorer_ui::navigation_pane::GdriveNavigationProfile> {
    load_gdrive_profiles()
        .into_iter()
        .map(|profile| {
            let available =
                crate::credentials::load_windows_credential(&profile.credential_target())
                    .ok()
                    .flatten()
                    .is_some();
            explorer_ui::navigation_pane::GdriveNavigationProfile {
                alias: profile.alias.clone(),
                label: profile.alias,
                container_identity: profile.container_identity,
                available,
            }
        })
        .collect()
}

pub fn configured_sftp_navigation_profiles()
-> Vec<explorer_ui::navigation_pane::SftpNavigationProfile> {
    load_sftp_profiles()
        .into_iter()
        .map(|profile| {
            let available = profile.host_key_fingerprint.is_some()
                && crate::credentials::load_windows_credential(&profile.credential_target())
                    .ok()
                    .flatten()
                    .is_some();
            explorer_ui::navigation_pane::SftpNavigationProfile {
                alias: profile.public_identity().to_owned(),
                label: profile.public_identity().to_owned(),
                container_identity: profile.container_identity,
                available,
            }
        })
        .collect()
}

pub fn wsl_navigation_distributions_from_names(
    names: impl IntoIterator<Item = String>,
) -> Vec<explorer_ui::navigation_pane::WslNavigationDistribution> {
    let mut names = names
        .into_iter()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>();
    names.sort_by(|left, right| left.to_ascii_lowercase().cmp(&right.to_ascii_lowercase()));
    names.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    names
        .into_iter()
        .map(
            |name| explorer_ui::navigation_pane::WslNavigationDistribution {
                label: name.clone(),
                name,
                available: true,
            },
        )
        .collect()
}

pub fn discover_wsl_navigation_distributions()
-> Vec<explorer_ui::navigation_pane::WslNavigationDistribution> {
    wsl_navigation_distributions_from_names(lxss_distribution_names())
}

#[cfg(windows)]
fn lxss_distribution_names() -> Vec<String> {
    lxss_distribution_names_from(windows::Win32::System::Registry::HKEY_CURRENT_USER)
}

#[cfg(not(windows))]
fn lxss_distribution_names() -> Vec<String> {
    Vec::new()
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "WSL distro names live in the per-user Lxss registry and require Win32 key enumeration"
)]
fn lxss_distribution_names_from(root: windows::Win32::System::Registry::HKEY) -> Vec<String> {
    use windows::{
        Win32::{
            Foundation::ERROR_NO_MORE_ITEMS,
            System::Registry::{
                HKEY, KEY_READ, REG_VALUE_TYPE, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW,
                RegGetValueW, RegOpenKeyExW,
            },
        },
        core::{HSTRING, PCWSTR, PWSTR},
    };

    const LXSS: &str = r"Software\Microsoft\Windows\CurrentVersion\Lxss";
    const MAX_NAME_BYTES: u32 = 64 * 1024;

    let path = HSTRING::from(LXSS);
    let mut key = HKEY::default();
    // SAFETY: `path` is a live NUL-terminated registry path; `key` is a writable out-parameter.
    if unsafe { RegOpenKeyExW(root, PCWSTR(path.as_ptr()), Some(0), KEY_READ, &raw mut key) }
        .is_err()
    {
        return Vec::new();
    }
    struct KeyGuard(HKEY);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an opened HKEY owned exclusively by this guard.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
    let guard = KeyGuard(key);
    let mut names = Vec::new();
    let mut index = 0_u32;
    loop {
        let mut name_buf = [0_u16; 256];
        let mut name_len = 256_u32;
        // SAFETY: `name_buf`/`name_len` describe a writable UTF-16 buffer for the duration of the call.
        let status = unsafe {
            RegEnumKeyExW(
                guard.0,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &raw mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if status.is_err() {
            break;
        }
        index = index.saturating_add(1);
        let Some(end) = usize::try_from(name_len)
            .ok()
            .filter(|end| *end <= name_buf.len())
        else {
            continue;
        };
        let subkey = String::from_utf16_lossy(&name_buf[..end]);
        if subkey.is_empty() {
            continue;
        }
        let subpath = format!(r"{LXSS}\{subkey}");
        let subpath = HSTRING::from(subpath.as_str());
        let value_name = HSTRING::from("DistributionName");
        let mut size = 0_u32;
        let mut kind = REG_VALUE_TYPE::default();
        // SAFETY: path and value name are live HSTRINGs; size is a writable out-parameter.
        let probe = unsafe {
            RegGetValueW(
                root,
                PCWSTR(subpath.as_ptr()),
                PCWSTR(value_name.as_ptr()),
                RRF_RT_REG_SZ,
                Some(&raw mut kind),
                None,
                Some(&raw mut size),
            )
        };
        if probe.is_err() || size == 0 || size > MAX_NAME_BYTES {
            continue;
        }
        let Ok(byte_len) = usize::try_from(size) else {
            continue;
        };
        let mut bytes = vec![0_u8; byte_len];
        // SAFETY: `bytes` is sized from the previous probe and remains live for this read.
        let read = unsafe {
            RegGetValueW(
                root,
                PCWSTR(subpath.as_ptr()),
                PCWSTR(value_name.as_ptr()),
                RRF_RT_REG_SZ,
                Some(&raw mut kind),
                Some(bytes.as_mut_ptr().cast::<std::ffi::c_void>()),
                Some(&raw mut size),
            )
        };
        if read.is_err() {
            continue;
        }
        let words = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .take_while(|word| *word != 0)
            .collect::<Vec<_>>();
        if let Ok(name) = String::from_utf16(&words)
            && !name.is_empty()
        {
            names.push(name);
        }
    }
    names
}

pub fn start_adb_navigation_refresh() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(5));
                explorer_ui::navigation_pane::configure_adb_navigation_devices(
                    discover_adb_navigation_devices(),
                );
                explorer_ui::navigation_pane::configure_wsl_navigation_distributions(
                    discover_wsl_navigation_distributions(),
                );
            }
        });
    });
}

fn load_ftp_profiles() -> Vec<explorer_model::FtpProfile> {
    let Some(path) = remote_profiles_path("ftp-profiles.json") else {
        return Vec::new();
    };
    let raw: Vec<explorer_model::FtpProfile> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let collapsed = explorer_model::collapse_ftp_profiles_to_host(raw.clone());
    if collapsed.profiles != raw {
        migrate_retired_host_credentials("SuperExplorer/FTP", &collapsed.retired_aliases);
        let _ = write_remote_profiles(&path, &collapsed.profiles);
    }
    collapsed.profiles
}

fn load_gdrive_profiles() -> Vec<explorer_model::GdriveProfile> {
    let Some(local) = explorer_common::paths::local_app_data() else {
        return Vec::new();
    };
    let path = std::path::PathBuf::from(local)
        .join("RustGpuiExplorer")
        .join("remote")
        .join("gdrive-profiles.json");
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn load_sftp_profiles() -> Vec<explorer_model::SftpProfile> {
    let Some(path) = remote_profiles_path("sftp-profiles.json") else {
        return Vec::new();
    };
    let raw: Vec<explorer_model::SftpProfile> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let collapsed = explorer_model::collapse_sftp_profiles_to_host(raw.clone());
    if collapsed.profiles != raw {
        migrate_retired_host_credentials("SuperExplorer/SFTP", &collapsed.retired_aliases);
        let _ = write_remote_profiles(&path, &collapsed.profiles);
    }
    collapsed.profiles
}

fn remote_profiles_path(file_name: &str) -> Option<std::path::PathBuf> {
    let local = explorer_common::paths::local_app_data()?;
    Some(
        std::path::PathBuf::from(local)
            .join("RustGpuiExplorer")
            .join("remote")
            .join(file_name),
    )
}

fn write_remote_profiles<T: serde::Serialize>(
    path: &std::path::Path,
    profiles: &[T],
) -> Result<(), String> {
    let directory = path
        .parent()
        .ok_or_else(|| "Remote profile path is invalid.".to_owned())?;
    std::fs::create_dir_all(directory)
        .map_err(|_| "Unable to create the remote profile directory.".to_owned())?;
    let bytes = serde_json::to_vec_pretty(profiles)
        .map_err(|_| "Unable to encode remote profiles.".to_owned())?;
    let temporary = directory.join(format!(
        "{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("profiles.json")
    ));
    std::fs::write(&temporary, bytes).map_err(|_| "Unable to write remote profiles.".to_owned())?;
    replace_profile_file(&temporary, path)
}

fn migrate_retired_host_credentials(prefix: &str, retired: &[(String, String)]) {
    for (old_alias, new_alias) in retired {
        let old_target = format!("{prefix}/{old_alias}");
        let new_target = format!("{prefix}/{new_alias}");
        let Ok(Some(secret)) = crate::credentials::load_windows_credential(&old_target) else {
            continue;
        };
        if crate::credentials::load_windows_credential(&new_target)
            .ok()
            .flatten()
            .is_none()
        {
            let _ = crate::credentials::store_windows_credential(&new_target, secret);
        }
        let _ = crate::credentials::remove_windows_credential(&old_target);
    }
}

#[derive(Clone)]
struct RemoteClipboard {
    mode: ClipboardMode,
    items: Vec<ItemDescriptor>,
    token: [u8; 32],
    native_sequence_at_capture: u32,
}

type NativeClipboardSnapshot = (Vec<ItemDescriptor>, ClipboardMode, Option<[u8; 32]>);

fn project_remote_clipboard_state(
    state: ClipboardState,
    internal: Option<&RemoteClipboard>,
    sequence: u32,
) -> ClipboardState {
    let Some(internal) = internal.filter(|value| value.native_sequence_at_capture == sequence)
    else {
        return state;
    };
    let generation = match state {
        ClipboardState::None { generation }
        | ClipboardState::Unsupported { generation, .. }
        | ClipboardState::External { generation, .. }
        | ClipboardState::Owned { generation, .. } => generation,
    };
    ClipboardState::Owned {
        mode: internal.mode,
        items: internal.items.clone(),
        effects: if internal.mode == ClipboardMode::Copy {
            TransferEffects::COPY
        } else {
            TransferEffects::MOVE
        },
        generation,
    }
}

fn select_remote_paste_sources(
    native: Option<NativeClipboardSnapshot>,
    internal: Option<RemoteClipboard>,
    current_sequence: u32,
) -> (Vec<ItemDescriptor>, ClipboardMode) {
    match (native, internal) {
        (Some((_native_items, _native_mode, native_token)), Some(value))
            if native_token == Some(value.token)
                || current_sequence == value.native_sequence_at_capture =>
        {
            (value.items, value.mode)
        }
        (Some((native_items, native_mode, _)), _) => (native_items, native_mode),
        (None, Some(value)) if current_sequence == value.native_sequence_at_capture => {
            (value.items, value.mode)
        }
        (None, _) => (Vec::new(), ClipboardMode::Copy),
    }
}

fn mint_clipboard_token() -> [u8; 32] {
    let first = uuid::Uuid::new_v4();
    let second = uuid::Uuid::new_v4();
    let mut token = [0_u8; 32];
    token[..16].copy_from_slice(first.as_bytes());
    token[16..].copy_from_slice(second.as_bytes());
    token
}

pub struct RemoteExplorerService {
    inner: Arc<dyn ExplorerService>,
    providers: Arc<RemoteProviderRegistry>,
    sender: SyncSender<ExplorerEvent>,
    receiver: Mutex<Receiver<ExplorerEvent>>,
    clipboard: Arc<Mutex<Option<RemoteClipboard>>>,
    clipboard_generation: Arc<Mutex<u64>>,
    clipboard_staging: Arc<Mutex<Option<tempfile::TempDir>>>,
    open_staging: Arc<Mutex<Vec<tempfile::TempDir>>>,
    active_drag_staging:
        Arc<Mutex<std::collections::HashMap<explorer_common::RequestId, ActiveRemoteDrag>>>,
    active_remote_requests: Arc<
        Mutex<
            std::collections::HashMap<
                explorer_common::RequestId,
                explorer_model::CancellationToken,
            >,
        >,
    >,
}

struct ActiveRemoteRequestGuard {
    request_id: explorer_common::RequestId,
    active: Arc<
        Mutex<
            std::collections::HashMap<
                explorer_common::RequestId,
                explorer_model::CancellationToken,
            >,
        >,
    >,
}

impl Drop for ActiveRemoteRequestGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.active.lock() {
            active.remove(&self.request_id);
        }
    }
}

struct ActiveRemoteDrag {
    staging: tempfile::TempDir,
    remote_items: Vec<ItemDescriptor>,
    move_after_drop: bool,
}

#[cfg(not(test))]
const REMOTE_DRAG_DESTINATION_SETTLE: std::time::Duration = std::time::Duration::from_secs(3);
#[cfg(test)]
const REMOTE_DRAG_DESTINATION_SETTLE: std::time::Duration = std::time::Duration::from_millis(10);
#[cfg(not(test))]
const REMOTE_DRAG_STAGING_RETENTION: std::time::Duration = std::time::Duration::from_secs(30);
#[cfg(test)]
const REMOTE_DRAG_STAGING_RETENTION: std::time::Duration = std::time::Duration::from_millis(20);

impl RemoteExplorerService {
    pub fn new(inner: Arc<dyn ExplorerService>, providers: Arc<RemoteProviderRegistry>) -> Self {
        let (sender, receiver) = std::sync::mpsc::sync_channel(256);
        Self {
            inner,
            providers,
            sender,
            receiver: Mutex::new(receiver),
            clipboard: Arc::new(Mutex::new(None)),
            clipboard_generation: Arc::new(Mutex::new(0)),
            clipboard_staging: Arc::new(Mutex::new(None)),
            open_staging: Arc::new(Mutex::new(Vec::new())),
            active_drag_staging: Arc::new(Mutex::new(std::collections::HashMap::new())),
            active_remote_requests: Arc::new(Mutex::new(std::collections::HashMap::new())),
        }
    }

    fn track_remote_request(
        &self,
        context: &explorer_model::RequestContext,
    ) -> Result<ActiveRemoteRequestGuard, ExplorerServiceError> {
        self.active_remote_requests
            .lock()
            .map_err(|_| ExplorerServiceError::Internal)?
            .insert(context.request_id, context.cancellation.clone());
        Ok(ActiveRemoteRequestGuard {
            request_id: context.request_id,
            active: Arc::clone(&self.active_remote_requests),
        })
    }

    fn cancel_remote_request(
        &self,
        request_id: explorer_common::RequestId,
    ) -> Result<bool, ExplorerServiceError> {
        let cancellation = self
            .active_remote_requests
            .lock()
            .map_err(|_| ExplorerServiceError::Internal)?
            .get(&request_id)
            .cloned();
        if let Some(cancellation) = cancellation {
            cancellation.cancel();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn is_remote(location: &LocationDescriptor) -> bool {
        matches!(location, LocationDescriptor::Virtual(location) if explorer_model::is_remote_provider_id(&location.provider_id))
    }

    fn invalidate_remote_clipboard_for_local_replacement(
        &self,
    ) -> Result<(), ExplorerServiceError> {
        let mut clipboard = self
            .clipboard
            .lock()
            .map_err(|_| ExplorerServiceError::Internal)?;
        let mut staging = self
            .clipboard_staging
            .lock()
            .map_err(|_| ExplorerServiceError::Internal)?;
        *clipboard = None;
        *staging = None;
        Ok(())
    }

    fn submit_navigation(
        &self,
        context: explorer_model::RequestContext,
        location: LocationDescriptor,
    ) -> Result<(), ExplorerServiceError> {
        arm_request_deadline(&context);
        let active_request = self.track_remote_request(&context)?;
        let providers = Arc::clone(&self.providers);
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let _active_request = active_request;
            let outcome = (|| {
                let LocationDescriptor::Virtual(remote) = &location else {
                    return Err(anyhow::anyhow!("remote location is invalid"));
                };
                let provider = providers.resolve(&location)?;
                let entries = provider.list(remote, &context.cancellation)?;
                if context.cancellation.is_cancelled() {
                    return Ok(());
                }
                let title = remote
                    .components
                    .last()
                    .cloned()
                    .or_else(|| remote.public_authority.clone())
                    .unwrap_or_else(|| remote.provider_id.to_uppercase());
                sender
                    .send(ExplorerEvent::LocationResolved {
                        context: context.clone(),
                        metadata: LocationMetadata {
                            descriptor: location.clone(),
                            display_title: title,
                            can_go_up: !remote.components.is_empty(),
                            can_write: true,
                        },
                    })
                    .map_err(|_| anyhow::anyhow!("remote event receiver disconnected"))?;
                let rows = entries.into_iter().filter_map(remote_file_entry).collect();
                sender
                    .send(ExplorerEvent::DirectoryBatch {
                        context: context.clone(),
                        entries: rows,
                    })
                    .map_err(|_| anyhow::anyhow!("remote event receiver disconnected"))?;
                sender
                    .send(ExplorerEvent::DirectoryFinished {
                        context: context.clone(),
                    })
                    .map_err(|_| anyhow::anyhow!("remote event receiver disconnected"))?;
                Ok::<_, anyhow::Error>(())
            })();
            if let Err(error) = outcome
                && !context.cancellation.is_cancelled()
            {
                let _ = sender.send(remote_failed(
                    context,
                    "Remote directory is unavailable.",
                    error,
                ));
            }
        });
        Ok(())
    }

    fn submit_search(
        &self,
        context: explorer_model::RequestContext,
        location: LocationDescriptor,
        input: explorer_model::SearchInput,
    ) -> Result<(), ExplorerServiceError> {
        let active_request = {
            let mut active = self
                .active_remote_requests
                .lock()
                .map_err(|_| ExplorerServiceError::Internal)?;
            if active.len() >= 4 {
                return Err(ExplorerServiceError::Overloaded);
            }
            active.insert(context.request_id, context.cancellation.clone());
            ActiveRemoteRequestGuard {
                request_id: context.request_id,
                active: Arc::clone(&self.active_remote_requests),
            }
        };
        arm_request_deadline(&context);
        let providers = Arc::clone(&self.providers);
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let _active_request = active_request;
            explorer_search::execute_listing_search(
                &context,
                &location,
                &input,
                &sender,
                |directory| {
                    let LocationDescriptor::Virtual(remote) = directory else {
                        return Err("Invalid remote search directory".to_owned());
                    };
                    let provider = providers
                        .resolve(directory)
                        .map_err(|_| "Remote search provider is unavailable".to_owned())?;
                    let entries = provider
                        .list(remote, &context.cancellation)
                        .map_err(|_| "Unable to read a remote search directory".to_owned())?;
                    let mut rows = Vec::new();
                    for entry in entries {
                        let LocationDescriptor::Virtual(child) = &entry.location else {
                            continue;
                        };
                        if child.provider_id != remote.provider_id
                            || child.container_identity != remote.container_identity
                            || child.container_generation != remote.container_generation
                            || child.public_authority != remote.public_authority
                            || child.components.len() != remote.components.len() + 1
                            || !child.components.starts_with(&remote.components)
                        {
                            continue;
                        }
                        let recurse = entry.kind == RemoteEntryKind::Directory;
                        if let Some(entry) = remote_file_entry(entry) {
                            rows.push(explorer_search::ListingEntry { entry, recurse });
                        }
                    }
                    Ok(rows)
                },
            );
        });
        Ok(())
    }

    fn submit_ancestry(
        &self,
        context: explorer_model::RequestContext,
        location: LocationDescriptor,
    ) -> Result<(), ExplorerServiceError> {
        arm_request_deadline(&context);
        let active_request = self.track_remote_request(&context)?;
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let _active_request = active_request;
            let LocationDescriptor::Virtual(remote) = location else {
                return;
            };
            let mut segments = Vec::with_capacity(remote.components.len().saturating_add(1));
            for count in 0..=remote.components.len() {
                let mut segment_location = remote.clone();
                segment_location.components.truncate(count);
                segment_location.entry_id = None;
                let location = LocationDescriptor::Virtual(segment_location);
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                location.hash(&mut hasher);
                segments.push(explorer_model::BreadcrumbSegment {
                    id: explorer_model::BreadcrumbSegmentId(hasher.finish()),
                    display_name: if count == 0 {
                        remote
                            .public_authority
                            .clone()
                            .unwrap_or_else(|| remote.provider_id.to_uppercase())
                    } else {
                        remote.components[count - 1].clone()
                    },
                    location,
                    icon_hint: if count == 0 {
                        explorer_model::BreadcrumbIconHint::Namespace
                    } else {
                        explorer_model::BreadcrumbIconHint::Folder
                    },
                    is_container: true,
                });
            }
            if sender
                .send(ExplorerEvent::AncestryBatch {
                    context: context.clone(),
                    segments,
                })
                .is_ok()
            {
                let _ = sender.send(ExplorerEvent::AncestryFinished {
                    context,
                    outcome: explorer_model::BreadcrumbTerminal::Finished,
                });
            }
        });
        Ok(())
    }

    fn submit_child_containers(
        &self,
        context: explorer_model::RequestContext,
        parent: LocationDescriptor,
        segment_id: explorer_model::BreadcrumbSegmentId,
        menu_generation: u64,
    ) -> Result<(), ExplorerServiceError> {
        arm_request_deadline(&context);
        let active_request = self.track_remote_request(&context)?;
        let providers = Arc::clone(&self.providers);
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let _active_request = active_request;
            let result = (|| {
                let LocationDescriptor::Virtual(remote) = &parent else {
                    anyhow::bail!("remote parent is invalid");
                };
                providers
                    .resolve(&parent)?
                    .list(remote, &context.cancellation)
                    .map(|entries| {
                        entries
                            .into_iter()
                            .filter_map(remote_child_container)
                            .collect::<Vec<_>>()
                    })
            })();
            let outcome = match result {
                Ok(children) => {
                    let _ = sender.send(ExplorerEvent::ChildContainersBatch {
                        context: context.clone(),
                        segment_id,
                        menu_generation,
                        children,
                    });
                    explorer_model::BreadcrumbTerminal::Finished
                }
                Err(_) if context.cancellation.is_cancelled() => {
                    explorer_model::BreadcrumbTerminal::Cancelled
                }
                Err(error) => explorer_model::BreadcrumbTerminal::Failed(remote_error(
                    "remote child enumeration",
                    "Remote folders could not be expanded.",
                    error,
                )),
            };
            let _ = sender.send(ExplorerEvent::ChildContainersFinished {
                context,
                segment_id,
                menu_generation,
                outcome,
            });
        });
        Ok(())
    }

    fn submit_operation(
        &self,
        context: explorer_model::RequestContext,
        kind: FileOperationKind,
    ) -> Result<(), ExplorerServiceError> {
        arm_request_deadline(&context);
        let active_request = self.track_remote_request(&context)?;
        let providers = Arc::clone(&self.providers);
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let _active_request = active_request;
            let result = execute_operation(&providers, &kind, &context, &sender);
            let outcome = match result {
                Ok(outcome) => outcome,
                Err(_) if context.cancellation.is_cancelled() => OperationTerminal::Cancelled,
                Err(error) => OperationTerminal::Failed(remote_error(
                    "remote file operation",
                    "The remote file operation failed.",
                    error,
                )),
            };
            let _ = sender.send(ExplorerEvent::OperationFinished { context, outcome });
        });
        Ok(())
    }

    fn submit_copy_or_cut(
        &self,
        items: Vec<ItemDescriptor>,
        mode: ClipboardMode,
    ) -> Result<(), ExplorerServiceError> {
        if items.is_empty() {
            return Err(ExplorerServiceError::Internal);
        }
        let token = mint_clipboard_token();
        *self
            .clipboard
            .lock()
            .map_err(|_| ExplorerServiceError::Internal)? = Some(RemoteClipboard {
            mode,
            items: items.clone(),
            token,
            native_sequence_at_capture: crate::shell::native_clipboard_sequence(),
        });
        let mut generation = self
            .clipboard_generation
            .lock()
            .map_err(|_| ExplorerServiceError::Internal)?;
        *generation = generation.saturating_add(1);
        self.sender
            .try_send(ExplorerEvent::ClipboardChanged {
                state: ClipboardState::Owned {
                    mode,
                    items: items.clone(),
                    effects: if mode == ClipboardMode::Copy {
                        TransferEffects::COPY
                    } else {
                        TransferEffects::MOVE
                    },
                    generation: *generation,
                },
            })
            .map_err(map_send_error)?;

        let providers = Arc::clone(&self.providers);
        let staging = Arc::clone(&self.clipboard_staging);
        let clipboard = Arc::clone(&self.clipboard);
        let sender = self.sender.clone();
        let publication_generation = Arc::clone(&self.clipboard_generation);
        tracing::info!(
            item_count = items.len(),
            ?mode,
            "remote clipboard staging started"
        );
        std::thread::spawn(move || {
            log_remote_clipboard_progress(&format!(
                "phase=staging_started selected={} mode={mode:?}",
                items.len()
            ));
            let cancellation = explorer_model::CancellationToken::new();
            let root = match tempfile::Builder::new()
                .prefix("superexplorer-remote-clipboard-")
                .tempdir()
            {
                Ok(root) => root,
                Err(error) => {
                    log_remote_clipboard_failure(&format!(
                        "reason=staging_directory_failed error={error}"
                    ));
                    return;
                }
            };
            let mut native_items = Vec::with_capacity(items.len());
            for item in items {
                if let LocationDescriptor::Virtual(remote) = &item.location {
                    let Some(name) = remote.components.last() else {
                        log_remote_clipboard_failure(&format!(
                            "reason=remote_item_has_no_name provider={}",
                            remote.provider_id
                        ));
                        return;
                    };
                    let target = root.path().join(name);
                    let provider = match providers.resolve(&item.location) {
                        Ok(provider) => provider,
                        Err(error) => {
                            log_remote_clipboard_failure(&format!(
                                "reason=provider_unavailable provider={} error={error}",
                                remote.provider_id
                            ));
                            return;
                        }
                    };
                    if let Err(error) = provider.download(remote, &target, &cancellation) {
                        log_remote_clipboard_failure(&format!(
                            "reason=download_failed provider={} name={name} error={error}",
                            remote.provider_id
                        ));
                        return;
                    }
                    native_items.push(ItemDescriptor {
                        id: item.id,
                        location: LocationDescriptor::file_system(target),
                    });
                } else {
                    native_items.push(item);
                }
            }
            // External consumers receive a copy. A remote cut remains a move only when pasted
            // back through SuperExplorer, where completion can be observed before deletion.
            if !clipboard
                .lock()
                .is_ok_and(|value| value.as_ref().is_some_and(|value| value.token == token))
            {
                tracing::info!("remote clipboard staging discarded because copy selection changed");
                return;
            }
            if let Err(error) = crate::shell::publish_native_file_clipboard_with_token(
                native_items,
                ClipboardMode::Copy,
                Some(token),
            ) {
                log_remote_clipboard_failure(&format!(
                    "reason=native_clipboard_publish_failed error={error}"
                ));
            } else if let Ok(mut current_clipboard) = clipboard.lock()
                && let Some(current) = current_clipboard
                    .as_mut()
                    .filter(|value| value.token == token)
            {
                current.native_sequence_at_capture =
                    crate::shell::native_clipboard_sequence();
                if let Ok(mut roots) = staging.lock() {
                    *roots = Some(root);
                }
                tracing::info!(
                    sequence = current.native_sequence_at_capture,
                    item_count = current.items.len(),
                    "remote clipboard publication ready"
                );
                let generation = publication_generation
                    .lock()
                    .map(|mut generation| {
                        *generation = generation.saturating_add(1);
                        *generation
                    })
                    .unwrap_or(0);
                let _ = sender.try_send(ExplorerEvent::ClipboardChanged {
                    state: ClipboardState::Owned {
                        mode: current.mode,
                        items: current.items.clone(),
                        effects: if current.mode == ClipboardMode::Copy {
                            TransferEffects::COPY
                        } else {
                            TransferEffects::MOVE
                        },
                        generation,
                    },
                });
                let sequence = current.native_sequence_at_capture;
                drop(current_clipboard);
                log_remote_clipboard_progress(&format!(
                    "phase=publication_ready sequence={sequence}"
                ));
            }
        });
        Ok(())
    }

    fn submit_paste(
        &self,
        context: explorer_model::RequestContext,
        destination: LocationDescriptor,
        conflict: explorer_model::ConflictDecision,
    ) -> Result<(), ExplorerServiceError> {
        arm_request_deadline(&context);
        let active_request = self.track_remote_request(&context)?;
        let providers = Arc::clone(&self.providers);
        let sender = self.sender.clone();
        let clipboard = Arc::clone(&self.clipboard);
        let generation = Arc::clone(&self.clipboard_generation);
        let clipboard_staging = Arc::clone(&self.clipboard_staging);
        std::thread::spawn(move || {
            let _active_request = active_request;
            // The Windows clipboard is authoritative when another application replaces a
            // previously owned remote clipboard. Retain internal remote cut semantics only when
            // the staged native object carries the matching private ownership token.
            let mut internal = clipboard.lock().ok().and_then(|value| value.clone());
            let current_sequence = crate::shell::native_clipboard_sequence();
            // Ctrl+C has already made these remote items authoritative. While
            // the native sequence is unchanged, paste directly from the original
            // provider instead of reading a previous or still-staging CF_HDROP.
            let sources = if internal
                .as_ref()
                .is_some_and(|value| value.native_sequence_at_capture == current_sequence)
            {
                Ok(select_remote_paste_sources(
                    None,
                    internal.clone(),
                    current_sequence,
                ))
            } else {
                let native = crate::shell::read_native_file_clipboard_with_token()
                    .map_err(|error| anyhow::anyhow!(error.to_string()));
                let current_sequence = crate::shell::native_clipboard_sequence();
                // Staging can complete while the native read is in progress.
                internal = clipboard.lock().ok().and_then(|value| value.clone());
                match native {
                    Ok(native) => Ok(select_remote_paste_sources(
                        native,
                        internal.clone(),
                        current_sequence,
                    )),
                    Err(_)
                        if internal.as_ref().is_some_and(|value| {
                            current_sequence == value.native_sequence_at_capture
                        }) =>
                    {
                        Ok(select_remote_paste_sources(
                            None,
                            internal.clone(),
                            current_sequence,
                        ))
                    }
                    Err(error) => Err(error),
                }
            };
            let outcome = match sources {
                Ok((items, mode)) if !items.is_empty() => transfer_items(
                    &providers,
                    items,
                    destination,
                    mode,
                    conflict,
                    &context.cancellation,
                    &sender,
                    &context,
                ),
                Ok(_) => OperationTerminal::Failed(remote_error(
                    "remote clipboard paste",
                    "The clipboard does not contain files.",
                    anyhow::anyhow!("no CF_HDROP or remote items"),
                )),
                Err(error) => OperationTerminal::Failed(remote_error(
                    "remote clipboard paste",
                    "The file clipboard could not be read.",
                    error,
                )),
            };
            let cut_outcome = internal
                .as_ref()
                .filter(|value| value.mode == ClipboardMode::Cut)
                .map(|_| match &outcome {
                    OperationTerminal::Finished => Some(Vec::new()),
                    OperationTerminal::Partial { outcomes } => Some(
                        outcomes
                            .iter()
                            .filter(|outcome| outcome.result != OperationItemResult::Succeeded)
                            .filter_map(|outcome| outcome.item.clone())
                            .collect::<Vec<_>>(),
                    ),
                    OperationTerminal::Cancelled | OperationTerminal::Failed(_) => None,
                })
                .flatten();
            let _ = sender.send(ExplorerEvent::OperationFinished { context, outcome });
            if let Some(remaining) = cut_outcome {
                if let Ok(mut clipboard) = clipboard.lock() {
                    *clipboard = (!remaining.is_empty()).then_some(RemoteClipboard {
                        mode: ClipboardMode::Cut,
                        items: remaining.clone(),
                        token: internal
                            .as_ref()
                            .map_or_else(mint_clipboard_token, |value| value.token),
                        native_sequence_at_capture: crate::shell::native_clipboard_sequence(),
                    });
                }
                if remaining.is_empty()
                    && let Ok(mut staging) = clipboard_staging.lock()
                {
                    *staging = None;
                }
                if let Ok(mut generation) = generation.lock() {
                    *generation = generation.saturating_add(1);
                    let _ = sender.send(ExplorerEvent::ClipboardChanged {
                        state: if remaining.is_empty() {
                            ClipboardState::None {
                                generation: *generation,
                            }
                        } else {
                            ClipboardState::Owned {
                                mode: ClipboardMode::Cut,
                                items: remaining,
                                effects: TransferEffects::MOVE,
                                generation: *generation,
                            }
                        },
                    });
                }
            }
        });
        Ok(())
    }

    fn submit_remote_drag(
        &self,
        context: explorer_model::RequestContext,
        items: Vec<ItemDescriptor>,
        button: explorer_model::DragButton,
    ) -> Result<(), ExplorerServiceError> {
        arm_request_deadline(&context);
        let active_request = self.track_remote_request(&context)?;
        let providers = Arc::clone(&self.providers);
        let inner = Arc::clone(&self.inner);
        let staging = Arc::clone(&self.active_drag_staging);
        let sender = self.sender.clone();
        let requested_effect = crate::shell::requested_cross_filesystem_drag_effect();
        std::thread::spawn(move || {
            let _active_request = active_request;
            let result = (|| {
                if items.is_empty() {
                    anyhow::bail!("remote drag has no source items");
                }
                if items
                    .iter()
                    .any(|item| !matches!(item.location, LocationDescriptor::Virtual(_)))
                {
                    anyhow::bail!("remote drag contains a non-remote source item");
                }
                let root = tempfile::Builder::new()
                    .prefix("superexplorer-remote-drag-")
                    .tempdir()?;
                let mut local_items = Vec::with_capacity(items.len());
                let remote_items = items.clone();
                for item in items {
                    let LocationDescriptor::Virtual(remote) = &item.location else {
                        tracing::error!("remote drag source was not virtual after validation");
                        continue;
                    };
                    let name = remote
                        .components
                        .last()
                        .ok_or_else(|| anyhow::anyhow!("remote drag item has no name"))?;
                    let target = root.path().join(name);
                    providers.resolve(&item.location)?.download(
                        remote,
                        &target,
                        &context.cancellation,
                    )?;
                    local_items.push(ItemDescriptor {
                        id: item.id,
                        location: LocationDescriptor::file_system(target),
                    });
                }
                staging
                    .lock()
                    .map_err(|_| anyhow::anyhow!("remote drag staging lock failed"))?
                    .insert(
                        context.request_id,
                        ActiveRemoteDrag {
                            staging: root,
                            remote_items,
                            move_after_drop: requested_effect == explorer_model::DragEffect::Move,
                        },
                    );
                // Explorer expects a standard CF_HDROP source to offer both operations. The
                // modifier and target choose the performed effect returned by DoDragDrop.
                let allowed_effects = TransferEffects {
                    copy: true,
                    move_item: true,
                    link: false,
                };
                inner
                    .submit(ExplorerCommand::DataTransfer {
                        context: context.clone(),
                        request: DataTransferRequest::BeginDrag {
                            items: local_items,
                            allowed_effects,
                            button,
                        },
                    })
                    .map_err(|_| anyhow::anyhow!("native drag service rejected request"))?;
                Ok::<_, anyhow::Error>(())
            })();
            if let Err(error) = result {
                if let Ok(mut staging) = staging.lock() {
                    staging.remove(&context.request_id);
                }
                let _ = sender.send(remote_failed(
                    context,
                    "The remote item could not be prepared for dragging.",
                    error,
                ));
            }
        });
        Ok(())
    }

    fn submit_remote_open(
        &self,
        context: explorer_model::RequestContext,
        item: ItemDescriptor,
    ) -> Result<(), ExplorerServiceError> {
        arm_request_deadline(&context);
        let providers = Arc::clone(&self.providers);
        let inner = Arc::clone(&self.inner);
        let staging = Arc::clone(&self.open_staging);
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let LocationDescriptor::Virtual(remote) = &item.location else {
                    anyhow::bail!("remote item is invalid");
                };
                let name = remote
                    .components
                    .last()
                    .ok_or_else(|| anyhow::anyhow!("remote item has no name"))?;
                let root = tempfile::Builder::new()
                    .prefix("superexplorer-remote-open-")
                    .tempdir()?;
                let target = root.path().join(name);
                providers.resolve(&item.location)?.download(
                    remote,
                    &target,
                    &context.cancellation,
                )?;
                let local_item = ItemDescriptor {
                    id: item.id,
                    location: LocationDescriptor::file_system(target),
                };
                staging
                    .lock()
                    .map_err(|_| anyhow::anyhow!("remote open staging lock failed"))?
                    .push(root);
                inner
                    .submit(ExplorerCommand::OpenItem {
                        context: context.clone(),
                        item: local_item,
                        disposition: explorer_model::OpenDisposition::DefaultApplication,
                    })
                    .map_err(|_| anyhow::anyhow!("native open service rejected request"))?;
                Ok::<_, anyhow::Error>(())
            })();
            if let Err(error) = result {
                let _ = sender.send(remote_failed(
                    context,
                    "The remote file could not be opened.",
                    error,
                ));
            }
        });
        Ok(())
    }
}

impl ExplorerService for RemoteExplorerService {
    fn prepare_context_menu(&self, request: explorer_model::ContextMenuRequest) {
        self.inner.prepare_context_menu(request);
    }

    fn cache_telemetry_snapshot(&self) -> explorer_model::CacheTelemetrySnapshotV1 {
        self.inner.cache_telemetry_snapshot()
    }

    fn submit(&self, command: ExplorerCommand) -> Result<(), ExplorerServiceError> {
        let local_clipboard_replacement = matches!(
            &command,
            ExplorerCommand::DataTransfer {
                request: DataTransferRequest::Copy { items }
                    | DataTransferRequest::Cut { items },
                ..
            } if !items.is_empty() && items.iter().all(|item| !Self::is_remote(&item.location))
        );
        if local_clipboard_replacement {
            // The next Shell clipboard object is authoritative. Invalidate the previous remote
            // token/intent before delegating so a fast paste cannot observe stale remote sources.
            self.invalidate_remote_clipboard_for_local_replacement()?;
        }
        match command {
            ExplorerCommand::StartSearch {
                context,
                location,
                input,
                ..
            } if Self::is_remote(&location) => self.submit_search(context, location, input),
            ExplorerCommand::Navigate { context, location }
            | ExplorerCommand::Refresh { context, location }
                if Self::is_remote(&location) =>
            {
                self.submit_navigation(context, location)
            }
            ExplorerCommand::ResolveAncestry { context, location }
                if Self::is_remote(&location) =>
            {
                self.submit_ancestry(context, location)
            }
            ExplorerCommand::EnumerateChildContainers {
                context,
                parent,
                segment_id,
                menu_generation,
            } if Self::is_remote(&parent) => {
                self.submit_child_containers(context, parent, segment_id, menu_generation)
            }
            ExplorerCommand::OpenItem {
                context,
                item,
                disposition,
            } if Self::is_remote(&item.location) => {
                if disposition == explorer_model::OpenDisposition::DefaultApplication {
                    self.submit_remote_open(context, item)
                } else {
                    self.submit_navigation(context, item.location)
                }
            }
            ExplorerCommand::ExecuteFileOperation { context, request }
                if operation_is_remote(&request.kind) =>
            {
                self.submit_operation(context, request.kind)
            }
            ExplorerCommand::DataTransfer {
                context: _,
                request: DataTransferRequest::Copy { items },
            } if items.iter().any(|item| Self::is_remote(&item.location)) => {
                self.submit_copy_or_cut(items, ClipboardMode::Copy)
            }
            ExplorerCommand::DataTransfer {
                context: _,
                request: DataTransferRequest::Cut { items },
            } if items.iter().any(|item| Self::is_remote(&item.location)) => {
                self.submit_copy_or_cut(items, ClipboardMode::Cut)
            }
            ExplorerCommand::DataTransfer {
                context,
                request:
                    DataTransferRequest::Paste {
                        destination,
                        conflict,
                    },
            } if Self::is_remote(&destination)
                || self
                    .clipboard
                    .lock()
                    .ok()
                    .is_some_and(|value| value.is_some()) =>
            {
                self.submit_paste(context, destination, conflict)
            }
            ExplorerCommand::DataTransfer {
                context,
                request:
                    DataTransferRequest::DropExternal {
                        sources,
                        destination,
                        effect,
                        conflict,
                    },
            } if Self::is_remote(&destination) => {
                let active_request = self.track_remote_request(&context)?;
                let prepared = prepare_remote_external_drop(sources, effect);
                let providers = Arc::clone(&self.providers);
                let sender = self.sender.clone();
                std::thread::spawn(move || {
                    let _active_request = active_request;
                    let outcome = match prepared {
                        Ok((items, mode)) => transfer_items(
                            &providers,
                            items,
                            destination,
                            mode,
                            conflict,
                            &context.cancellation,
                            &sender,
                            &context,
                        ),
                        Err(error) => OperationTerminal::Failed(remote_error(
                            "remote external drop",
                            "The dropped files could not be transferred.",
                            error,
                        )),
                    };
                    let _ = sender.send(ExplorerEvent::OperationFinished { context, outcome });
                });
                Ok(())
            }
            ExplorerCommand::Cancel { request_id } => {
                if self.cancel_remote_request(request_id)? {
                    Ok(())
                } else {
                    self.inner.submit(ExplorerCommand::Cancel { request_id })
                }
            }
            ExplorerCommand::DataTransfer {
                context,
                request: DataTransferRequest::BeginDrag { items, button, .. },
            } if items.iter().any(|item| Self::is_remote(&item.location)) => {
                self.submit_remote_drag(context, items, button)
            }
            ExplorerCommand::LoadShellIcon { context, key } if Self::is_remote(&key.location) => {
                self.sender
                    .try_send(ExplorerEvent::ShellIconFailed {
                        context,
                        key,
                        reason: explorer_model::ShellIconFallbackReason::UnsupportedItem,
                    })
                    .map_err(map_send_error)
            }
            ExplorerCommand::LoadThumbnail {
                context,
                key,
                location,
                ..
            } if Self::is_remote(&location) => self
                .sender
                .try_send(ExplorerEvent::ThumbnailFinished {
                    context,
                    key,
                    outcome: explorer_model::ThumbnailTerminal::Fallback(
                        explorer_model::ThumbnailFallbackReason::Unsupported,
                    ),
                })
                .map_err(map_send_error),
            command => self.inner.submit(command),
        }
    }

    fn try_recv(&self) -> Result<Option<ExplorerEvent>, ExplorerServiceError> {
        match self
            .receiver
            .lock()
            .map_err(|_| ExplorerServiceError::Internal)?
            .try_recv()
        {
            Ok(event) => {
                remember_resolved_event(&event);
                Ok(Some(event))
            }
            Err(TryRecvError::Empty) => {
                let mut event = self.inner.try_recv()?;
                if let Some(ExplorerEvent::ClipboardChanged { state }) = event.as_mut() {
                    let internal = self
                        .clipboard
                        .lock()
                        .map_err(|_| ExplorerServiceError::Internal)?;
                    let sequence = crate::shell::native_clipboard_sequence();
                    let original = state.clone();
                    *state = project_remote_clipboard_state(
                        original.clone(),
                        internal.as_ref(),
                        sequence,
                    );
                    tracing::info!(
                        sequence,
                        retained_remote = *state != original,
                        "native clipboard observation reconciled"
                    );
                }
                if let Some(event) = event.as_ref() {
                    remember_resolved_event(event);
                }
                if let Some(ExplorerEvent::OperationFinished { context, outcome }) = event.as_ref()
                {
                    let active = self
                        .active_drag_staging
                        .lock()
                        .ok()
                        .and_then(|mut staging| staging.remove(&context.request_id));
                    if let Some(active) = active {
                        let performed_effect = crate::shell::take_last_native_drag_effect()
                            .or_else(|| {
                                cfg!(test).then_some(if active.move_after_drop {
                                    explorer_model::DragEffect::Move
                                } else {
                                    explorer_model::DragEffect::Copy
                                })
                            });
                        if active.move_after_drop
                            && performed_effect == Some(explorer_model::DragEffect::Move)
                            && matches!(outcome, OperationTerminal::Finished)
                        {
                            let providers = Arc::clone(&self.providers);
                            let sender = self.sender.clone();
                            let context = context.clone();
                            std::thread::spawn(move || {
                                // Explorer can return from DoDragDrop after accepting CF_HDROP while
                                // its file operation is still consuming the staged paths. Give the
                                // destination a bounded settle window before deleting remote sources.
                                std::thread::sleep(REMOTE_DRAG_DESTINATION_SETTLE);
                                let outcome = delete_remote_drag_sources(
                                    &providers,
                                    active.remote_items,
                                    &context.cancellation,
                                );
                                let _ = sender
                                    .send(ExplorerEvent::OperationFinished { context, outcome });
                                std::thread::sleep(
                                    REMOTE_DRAG_STAGING_RETENTION
                                        .saturating_sub(REMOTE_DRAG_DESTINATION_SETTLE),
                                );
                                drop(active.staging);
                            });
                            return Ok(None);
                        }
                        if matches!(outcome, OperationTerminal::Finished) {
                            // CF_HDROP consumers such as Explorer may complete the actual copy
                            // asynchronously after DoDragDrop returns. Retain ownership long enough
                            // for that consumer to finish reading every file in the staged tree.
                            std::thread::spawn(move || {
                                std::thread::sleep(REMOTE_DRAG_STAGING_RETENTION);
                                drop(active.staging);
                            });
                        }
                    }
                }
                Ok(event)
            }
            Err(TryRecvError::Disconnected) => Err(ExplorerServiceError::Disconnected),
        }
    }
}

fn delete_remote_drag_sources(
    providers: &RemoteProviderRegistry,
    items: Vec<ItemDescriptor>,
    cancellation: &explorer_model::CancellationToken,
) -> OperationTerminal {
    let mut outcomes = Vec::with_capacity(items.len());
    for item in items {
        let result = match &item.location {
            LocationDescriptor::Virtual(location) => providers
                .resolve(&item.location)
                .and_then(|provider| provider.delete(location, true, cancellation)),
            _ => Err(anyhow::anyhow!("remote drag move source is not remote")),
        };
        outcomes.push(OperationItemOutcome {
            item: Some(item),
            destination: None,
            result: match result {
                Ok(()) => OperationItemResult::Succeeded,
                Err(_) if cancellation.is_cancelled() => OperationItemResult::Cancelled,
                Err(error) => OperationItemResult::Failed(remote_error(
                    "remote drag move cleanup",
                    "The remote source could not be removed after the drop.",
                    error,
                )),
            },
        });
    }
    if outcomes
        .iter()
        .all(|outcome| outcome.result == OperationItemResult::Succeeded)
    {
        OperationTerminal::Finished
    } else {
        OperationTerminal::Partial { outcomes }
    }
}

fn prepare_remote_external_drop(
    sources: Vec<LocationDescriptor>,
    effect: explorer_model::DragEffect,
) -> anyhow::Result<(Vec<ItemDescriptor>, ClipboardMode)> {
    let mode = match effect {
        explorer_model::DragEffect::Copy => ClipboardMode::Copy,
        explorer_model::DragEffect::Move => ClipboardMode::Cut,
        explorer_model::DragEffect::None | explorer_model::DragEffect::Link => {
            anyhow::bail!("unsupported remote drop effect: {effect:?}")
        }
    };
    if sources.is_empty() {
        anyhow::bail!("remote drop has no source items");
    }
    let mut items = Vec::with_capacity(sources.len());
    for location in sources {
        let path = location
            .path()
            .ok_or_else(|| anyhow::anyhow!("remote drop source is not a local filesystem path"))?;
        if !path.is_absolute() {
            anyhow::bail!("remote drop source is not an absolute local filesystem path");
        }
        path.file_name()
            .ok_or_else(|| anyhow::anyhow!("remote drop source has no filename"))?;
        if !path.exists() {
            anyhow::bail!("remote drop source no longer exists: {}", path.display());
        }
        let id = explorer_model::ShellItemId::from_provider_bytes(
            path.as_os_str().to_string_lossy().as_bytes().to_vec(),
        )
        .ok_or_else(|| anyhow::anyhow!("remote drop source has no stable identity"))?;
        items.push(ItemDescriptor { id, location });
    }
    Ok((items, mode))
}

fn operation_is_remote(kind: &FileOperationKind) -> bool {
    match kind {
        FileOperationKind::CreateFolder { parent, .. }
        | FileOperationKind::CreateItem { parent, .. } => RemoteExplorerService::is_remote(parent),
        FileOperationKind::Rename { item, .. } | FileOperationKind::SetUnixMode { item, .. } => {
            RemoteExplorerService::is_remote(&item.location)
        }
        FileOperationKind::Copy { items, destination }
        | FileOperationKind::Move { items, destination } => {
            RemoteExplorerService::is_remote(destination)
                || items
                    .iter()
                    .any(|item| RemoteExplorerService::is_remote(&item.location))
        }
        FileOperationKind::RecycleDelete { items }
        | FileOperationKind::PermanentDelete { items, .. } => items
            .iter()
            .any(|item| RemoteExplorerService::is_remote(&item.location)),
        FileOperationKind::CreateShortcut { .. } => false,
    }
}

fn execute_operation(
    providers: &RemoteProviderRegistry,
    kind: &FileOperationKind,
    context: &explorer_model::RequestContext,
    sender: &SyncSender<ExplorerEvent>,
) -> anyhow::Result<OperationTerminal> {
    let cancellation = &context.cancellation;
    match kind {
        FileOperationKind::CreateFolder {
            parent: LocationDescriptor::Virtual(parent),
            name,
        } => {
            let mut child = parent.clone();
            child.components.push(name.clone());
            providers
                .resolve(&LocationDescriptor::Virtual(parent.clone()))?
                .create_directory(&child, cancellation)?;
            Ok(OperationTerminal::Finished)
        }
        FileOperationKind::Rename {
            item:
                ItemDescriptor {
                    location: LocationDescriptor::Virtual(source),
                    ..
                },
            new_name,
        } => {
            let mut destination = source.clone();
            *destination
                .components
                .last_mut()
                .ok_or_else(|| anyhow::anyhow!("remote item has no name"))? = new_name.clone();
            providers
                .resolve(&LocationDescriptor::Virtual(source.clone()))?
                .rename(source, &destination, cancellation)?;
            Ok(OperationTerminal::Finished)
        }
        FileOperationKind::SetUnixMode {
            item:
                ItemDescriptor {
                    location: LocationDescriptor::Virtual(location),
                    ..
                },
            mode,
        } => {
            providers
                .resolve(&LocationDescriptor::Virtual(location.clone()))?
                .set_unix_mode(location, *mode, cancellation)?;
            Ok(OperationTerminal::Finished)
        }
        FileOperationKind::PermanentDelete { items, .. }
        | FileOperationKind::RecycleDelete { items } => {
            let mut outcomes = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                if cancellation.is_cancelled() {
                    if outcomes.is_empty() {
                        return Ok(OperationTerminal::Cancelled);
                    }
                    outcomes.extend(items[index..].iter().cloned().map(|item| {
                        OperationItemOutcome {
                            item: Some(item),
                            destination: None,
                            result: OperationItemResult::Cancelled,
                        }
                    }));
                    return Ok(OperationTerminal::Partial { outcomes });
                }
                let result = match &item.location {
                    LocationDescriptor::Virtual(location) => providers
                        .resolve(&item.location)
                        .and_then(|provider| provider.delete(location, true, cancellation)),
                    _ => bail_mixed(),
                };
                outcomes.push(OperationItemOutcome {
                    item: Some(item.clone()),
                    destination: None,
                    result: match result {
                        Ok(()) => OperationItemResult::Succeeded,
                        Err(_) if cancellation.is_cancelled() => OperationItemResult::Cancelled,
                        Err(error) => OperationItemResult::Failed(remote_error(
                            "remote permanent delete",
                            "A remote item could not be deleted.",
                            error,
                        )),
                    },
                });
            }
            if outcomes
                .iter()
                .all(|outcome| outcome.result == OperationItemResult::Succeeded)
            {
                Ok(OperationTerminal::Finished)
            } else {
                Ok(OperationTerminal::Partial { outcomes })
            }
        }
        FileOperationKind::Copy { items, destination } => Ok(transfer_items(
            providers,
            items.clone(),
            destination.clone(),
            ClipboardMode::Copy,
            explorer_model::ConflictDecision::Prompt,
            cancellation,
            sender,
            context,
        )),
        FileOperationKind::Move { items, destination } => Ok(transfer_items(
            providers,
            items.clone(),
            destination.clone(),
            ClipboardMode::Cut,
            explorer_model::ConflictDecision::Prompt,
            cancellation,
            sender,
            context,
        )),
        _ => Err(anyhow::anyhow!("remote operation is unsupported")),
    }
}

fn bail_mixed<T>() -> anyhow::Result<T> {
    Err(anyhow::anyhow!("mixed local/remote delete is unsupported"))
}

struct TransferProgressReporter {
    sender: SyncSender<ExplorerEvent>,
    context: explorer_model::RequestContext,
    state: Arc<Mutex<TransferProgressState>>,
}

struct TransferProgressState {
    completed_items: usize,
    total_items: usize,
    completed_bytes: u64,
    total_bytes: Option<u64>,
    phase: TransferProgressPhase,
    current_item: Option<String>,
    last_emit: std::time::Instant,
    closed: bool,
}

impl TransferProgressReporter {
    fn new(
        sender: &SyncSender<ExplorerEvent>,
        context: &explorer_model::RequestContext,
        total_items: usize,
        total_bytes: Option<u64>,
    ) -> Self {
        let state = Arc::new(Mutex::new(TransferProgressState {
            completed_items: 0,
            total_items,
            completed_bytes: 0,
            total_bytes,
            phase: TransferProgressPhase::Preparing,
            current_item: None,
            last_emit: std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(1))
                .unwrap_or_else(std::time::Instant::now),
            closed: false,
        }));
        let heartbeat_state = Arc::clone(&state);
        let heartbeat_sender = sender.clone();
        let heartbeat_context = context.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(200));
                let mut state = heartbeat_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.closed || heartbeat_context.cancellation.is_cancelled() {
                    break;
                }
                if state.phase == TransferProgressPhase::Transferring {
                    emit_transfer_progress(&heartbeat_sender, &heartbeat_context, &mut state, true);
                }
            }
        });
        Self {
            sender: sender.clone(),
            context: context.clone(),
            state,
        }
    }

    fn preparing(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        emit_transfer_progress(&self.sender, &self.context, &mut state, true);
    }

    fn set_total_bytes(&self, total_bytes: Option<u64>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            return;
        }
        state.total_bytes = total_bytes;
        emit_transfer_progress(&self.sender, &self.context, &mut state, true);
    }

    fn start_item(&self, name: String) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            return;
        }
        state.current_item = Some(name);
        emit_transfer_progress(&self.sender, &self.context, &mut state, true);
    }

    fn add_bytes(&self, delta: u64) {
        if delta == 0 || self.context.cancellation.is_cancelled() {
            return;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            return;
        }
        state.phase = TransferProgressPhase::Transferring;
        state.completed_bytes = state.completed_bytes.saturating_add(delta);
        if state
            .total_bytes
            .is_some_and(|total| state.completed_bytes > total)
        {
            state.total_bytes = None;
        }
        emit_transfer_progress(&self.sender, &self.context, &mut state, false);
    }

    fn finish_item(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            return;
        }
        state.completed_items = state
            .completed_items
            .saturating_add(1)
            .min(state.total_items);
        state.current_item = None;
        emit_transfer_progress(&self.sender, &self.context, &mut state, true);
    }

    fn finalizing(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.phase = TransferProgressPhase::Finalizing;
        state.current_item = None;
        emit_transfer_progress(&self.sender, &self.context, &mut state, true);
        state.closed = true;
    }

    fn close(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
    }
}

fn emit_transfer_progress(
    sender: &SyncSender<ExplorerEvent>,
    context: &explorer_model::RequestContext,
    state: &mut TransferProgressState,
    force: bool,
) {
    // Provider callbacks only update the shared latest snapshot.  Publication
    // is bounded to the same 200 ms cadence used by the heartbeat, while phase
    // and terminal boundaries pass `force = true` and remain immediate.
    let due = state.last_emit.elapsed() >= std::time::Duration::from_millis(200);
    if !force && !due {
        return;
    }
    state.last_emit = std::time::Instant::now();
    let _ = sender.try_send(ExplorerEvent::OperationProgress {
        context: context.clone(),
        progress: OperationProgress {
            completed_items: state.completed_items,
            total_items: state.total_items,
            completed_bytes: state.completed_bytes,
            total_bytes: state.total_bytes,
            phase: state.phase,
            current_item: state.current_item.clone(),
        },
    });
}

fn transfer_items(
    providers: &RemoteProviderRegistry,
    items: Vec<ItemDescriptor>,
    destination: LocationDescriptor,
    mode: ClipboardMode,
    conflict: explorer_model::ConflictDecision,
    cancellation: &explorer_model::CancellationToken,
    sender: &SyncSender<ExplorerEvent>,
    context: &explorer_model::RequestContext,
) -> OperationTerminal {
    let conflict_resolver = |target: &LocationDescriptor| {
        prompt_transfer_overwrite(target).then_some(explorer_model::ConflictDecision::Replace)
    };
    let engine = TransferEngine::new(providers).with_conflict_resolver(&conflict_resolver);
    let reporter = TransferProgressReporter::new(sender, context, items.len(), None);
    reporter.preparing();
    let estimates = items
        .iter()
        .map(|item| engine.estimate_work_bytes(&item.location, &destination, cancellation))
        .collect::<Vec<_>>();
    let total_bytes = estimates
        .iter()
        .try_fold(0_u64, |total, bytes| total.checked_add((*bytes)?));
    reporter.set_total_bytes(total_bytes);
    let mut outcomes = Vec::with_capacity(items.len());
    for item in items.iter().cloned() {
        if cancellation.is_cancelled() {
            reporter.close();
            return OperationTerminal::Cancelled;
        }
        let item_name = match &item.location {
            LocationDescriptor::FileSystem(path) => path.file_name().map_or_else(
                || path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            ),
            LocationDescriptor::Virtual(remote) => remote
                .components
                .last()
                .cloned()
                .unwrap_or_else(|| item.location.editable_text()),
            _ => item.location.editable_text(),
        };
        reporter.start_item(item_name);
        let result = engine.transfer_with_conflict_and_progress(
            item.location.clone(),
            destination.clone(),
            if mode == ClipboardMode::Cut {
                TransferMode::Move
            } else {
                TransferMode::Copy
            },
            conflict,
            cancellation,
            &|bytes| reporter.add_bytes(bytes),
        );
        let item_result = match result.result {
            TransferResult::Succeeded => OperationItemResult::Succeeded,
            TransferResult::Skipped => OperationItemResult::Skipped,
            TransferResult::Cancelled => OperationItemResult::Cancelled,
            TransferResult::Partial { stage, diagnostic } => {
                OperationItemResult::Partial(remote_transfer_error(
                    stage.user_label(),
                    diagnostic,
                    "remote transfer partially completed",
                ))
            }
            TransferResult::Failed { stage, diagnostic } => OperationItemResult::Failed(
                remote_transfer_error(stage.user_label(), diagnostic, "remote transfer failed"),
            ),
        };
        outcomes.push(OperationItemOutcome {
            item: Some(item),
            destination: Some(destination.clone()),
            result: item_result,
        });
        reporter.finish_item();
    }
    reporter.finalizing();
    if outcomes
        .iter()
        .all(|outcome| outcome.result == OperationItemResult::Succeeded)
    {
        OperationTerminal::Finished
    } else if cancellation.is_cancelled()
        || outcomes
            .iter()
            .any(|outcome| outcome.result == OperationItemResult::Cancelled)
    {
        OperationTerminal::Cancelled
    } else {
        OperationTerminal::Partial { outcomes }
    }
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "TaskDialog uses borrowed strings on the transfer worker for a synchronous user decision"
)]
fn prompt_transfer_overwrite(target: &LocationDescriptor) -> bool {
    use windows::{
        Win32::{
            Foundation::{FreeLibrary, HWND},
            System::{
                LibraryLoader::{GetProcAddress, LoadLibraryW},
                Threading::GetCurrentProcessId,
            },
            UI::{
                Controls::{
                    TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TDF_ALLOW_DIALOG_CANCELLATION,
                    TDF_POSITION_RELATIVE_TO_WINDOW,
                },
                WindowsAndMessaging::{
                    GA_ROOTOWNER, GetAncestor, GetForegroundWindow, GetWindowThreadProcessId,
                    IsWindow,
                },
            },
        },
        core::{BOOL, HRESULT, HSTRING, PCWSTR, s, w},
    };
    let catalog = crate::locale::live_catalog();
    let title = HSTRING::from(catalog.t("dialog-transfer-conflict-title"));
    let content = HSTRING::from(format!(
        "{}\n\n{}",
        target.editable_text(),
        catalog.t("dialog-transfer-conflict-body")
    ));
    let replace = HSTRING::from(catalog.t("dialog-transfer-overwrite"));
    let cancel = HSTRING::from(catalog.t("transfer-cancel"));
    let buttons = [
        TASKDIALOG_BUTTON {
            nButtonID: 100,
            pszButtonText: PCWSTR(replace.as_ptr()),
        },
        TASKDIALOG_BUTTON {
            nButtonID: 101,
            pszButtonText: PCWSTR(cancel.as_ptr()),
        },
    ];
    // Keep consecutive choosers owned by the application, rather than the
    // previous chooser's disappearing HWND or another foreground application.
    let foreground = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOTOWNER) };
    let mut owner_process = 0;
    unsafe {
        GetWindowThreadProcessId(foreground, Some(&raw mut owner_process));
    }
    let owner = if unsafe { IsWindow(Some(foreground)) }.as_bool()
        && owner_process == unsafe { GetCurrentProcessId() }
    {
        foreground
    } else {
        HWND::default()
    };
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        pszMainInstruction: PCWSTR(title.as_ptr()),
        pszContent: PCWSTR(content.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: 101,
        ..TASKDIALOGCONFIG::default()
    };
    let mut selected = 101;
    // Resolve this optional v6 Common Controls entry point only at the call site.
    // Hosts without the app's v6 manifest must still start normally. Failure to
    // open the chooser must never authorize an overwrite.
    // SAFETY: the DLL name is static and NUL-terminated.
    let Ok(library) = (unsafe { LoadLibraryW(w!("comctl32.dll")) }) else {
        return false;
    };
    let procedure = unsafe { GetProcAddress(library, s!("TaskDialogIndirect")) };
    type TaskDialog = unsafe extern "system" fn(
        *const TASKDIALOGCONFIG,
        *mut i32,
        *mut i32,
        *mut BOOL,
    ) -> HRESULT;
    let result = procedure.is_some_and(|procedure| {
        // SAFETY: this is the documented ABI of comctl32!TaskDialogIndirect.
        let dialog: TaskDialog = unsafe { std::mem::transmute(procedure) };
        // SAFETY: config, buttons and every UTF-16 string outlive this synchronous call.
        unsafe {
            dialog(
                &raw const config,
                &raw mut selected,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        }
        .is_ok()
    });
    // SAFETY: the dialog has returned, and no pointer into the DLL escapes this function.
    let _ = unsafe { FreeLibrary(library) };
    // Closing the dialog, Escape, or a dialog creation error all cancel the transfer.
    result && selected == 100
}

#[cfg(not(windows))]
fn prompt_transfer_overwrite(_: &LocationDescriptor) -> bool {
    false
}

fn remote_error(
    operation: &'static str,
    user: &'static str,
    error: impl std::fmt::Display,
) -> explorer_common::ExplorerError {
    explorer_common::ExplorerError::new(
        explorer_common::ExplorerErrorKind::Availability,
        operation,
        true,
        user,
        sanitise_remote_diagnostic(&error.to_string()),
    )
}

fn sanitise_remote_diagnostic(value: &str) -> String {
    let mut output = value.to_owned();
    for key in ["password", "passwd", "secret", "token"] {
        let mut search_from = 0;
        loop {
            let lower = output.to_ascii_lowercase();
            let Some(relative) = lower[search_from..].find(&format!("{key}=")) else {
                break;
            };
            let start = search_from + relative + key.len() + 1;
            let end = output[start..]
                .find(|character: char| character.is_whitespace() || character == '&')
                .map_or(output.len(), |relative| start + relative);
            output.replace_range(start..end, "[REDACTED]");
            search_from = start + "[REDACTED]".len();
        }
    }
    output
}

fn remote_transfer_error(
    stage: &'static str,
    diagnostic: String,
    technical_detail: &'static str,
) -> explorer_common::ExplorerError {
    explorer_common::ExplorerError::new(
        explorer_common::ExplorerErrorKind::Availability,
        stage,
        true,
        diagnostic,
        technical_detail,
    )
}

fn remote_failed(
    context: explorer_model::RequestContext,
    user: &'static str,
    error: impl std::fmt::Display,
) -> ExplorerEvent {
    ExplorerEvent::Failed {
        context,
        error: remote_error("remote provider", user, error),
    }
}

fn map_send_error<T>(error: TrySendError<T>) -> ExplorerServiceError {
    match error {
        TrySendError::Full(_) => ExplorerServiceError::Overloaded,
        TrySendError::Disconnected(_) => ExplorerServiceError::Disconnected,
    }
}

#[cfg(test)]
mod tests {
    // Native clipboard integration cases share a process-global Windows resource.
    // Drain each publisher before releasing its fixture or starting the next case.
    static REMOTE_FILE_CLIPBOARD_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn wait_for_clipboard_publication(service: &RemoteExplorerService) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while service.clipboard_staging.lock().unwrap().is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "native publication did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    use super::*;

    #[test]
    fn network_login_connects_server_roots_through_ipc_share() {
        for remote in [r"\\192.168.0.239", r"\\192.168.0.239\"] {
            assert_eq!(
                network_login_connection_remote("192.168.0.239", remote),
                r"\\192.168.0.239\IPC$"
            );
        }
        assert_eq!(
            network_login_connection_remote("server", r"\\server\share"),
            r"\\server\share"
        );
    }

    #[test]
    fn network_login_retries_only_for_rejected_credentials() {
        for rejected in [5_u32, 86, 1326, 1327, 2202, 1385] {
            assert!(
                network_login_rejected_credentials(rejected),
                "WIN32 code {rejected} must re-prompt"
            );
        }
        for other in [0_u32, 53, 67, 1219, 1222] {
            assert!(
                !network_login_rejected_credentials(other),
                "WIN32 code {other} must not re-prompt"
            );
        }
    }

    struct SearchProvider(&'static str);
    impl RemoteProvider for SearchProvider {
        fn provider_id(&self) -> &'static str {
            self.0
        }
        fn list(
            &self,
            parent: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<Vec<RemoteEntry>> {
            let (name, kind) = if parent.components.len() == 1 {
                ("動畫", RemoteEntryKind::Directory)
            } else {
                ("測試動畫.mp4", RemoteEntryKind::File)
            };
            let mut child = parent.clone();
            child.components.push(name.to_owned());
            Ok(vec![RemoteEntry {
                name: name.to_owned(),
                location: LocationDescriptor::Virtual(child),
                kind,
                size: Some(12000),
                unix_mode: None,
                modified_unix_seconds: None,
            }])
        }
        fn download(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &std::path::Path,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("search must not download")
        }
        fn upload(
            &self,
            _: &std::path::Path,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("search must not upload")
        }
        fn create_directory(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("search must not mutate")
        }
        fn rename(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("search must not mutate")
        }
        fn delete(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: bool,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("search must not mutate")
        }
    }

    #[test]
    fn remote_search_routes_all_provider_families_and_returns_nested_matches() {
        for provider in ["adb", "sftp", "ftp", "gdrive"] {
            let mut registry = RemoteProviderRegistry::default();
            registry
                .register(Arc::new(SearchProvider(provider)))
                .unwrap();
            let service =
                RemoteExplorerService::new(Arc::new(TelemetryService), Arc::new(registry));
            let LocationDescriptor::Virtual(mut root) = remote_location() else {
                unreachable!()
            };
            root.provider_id = provider.to_owned();
            let context = explorer_model::RequestContext::new(
                explorer_model::TabId::new(),
                explorer_model::Generation::new(1),
            );
            service
                .submit(ExplorerCommand::StartSearch {
                    context: context.clone(),
                    location: LocationDescriptor::Virtual(root),
                    input: explorer_model::SearchInput::new("測試 type:mp4 size:>10KB"),
                    engine: explorer_model::SearchEnginePreference::Mft,
                })
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let mut hits = Vec::new();
            loop {
                assert!(
                    std::time::Instant::now() < deadline,
                    "remote search timeout: {provider}"
                );
                match service.try_recv().unwrap() {
                    Some(ExplorerEvent::SearchBatch { entries, .. }) => hits.extend(entries),
                    Some(ExplorerEvent::SearchFinished { outcome, .. }) => {
                        assert!(matches!(outcome, explorer_model::SearchTerminal::Finished));
                        break;
                    }
                    _ => std::thread::yield_now(),
                }
            }
            assert_eq!(hits.len(), 1, "{provider}");
            assert_eq!(hits[0].display_name, "測試動畫.mp4");
        }
    }

    struct CancelProbeService {
        cancellations: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl ExplorerService for CancelProbeService {
        fn submit(&self, command: ExplorerCommand) -> Result<(), ExplorerServiceError> {
            if matches!(command, ExplorerCommand::Cancel { .. }) {
                self.cancellations
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }
            Ok(())
        }

        fn try_recv(&self) -> Result<Option<ExplorerEvent>, ExplorerServiceError> {
            Ok(None)
        }
    }

    #[test]
    fn remote_cancel_targets_exact_token_cleans_registry_and_delegates_unknown_requests() {
        let delegated = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let service = RemoteExplorerService::new(
            Arc::new(CancelProbeService {
                cancellations: Arc::clone(&delegated),
            }),
            Arc::new(RemoteProviderRegistry::default()),
        );
        let context = explorer_model::RequestContext::new(
            explorer_model::TabId::new(),
            explorer_model::Generation::new(1),
        );
        let guard = service
            .track_remote_request(&context)
            .expect("track remote request");
        service
            .submit(ExplorerCommand::Cancel {
                request_id: context.request_id,
            })
            .expect("cancel active remote request");
        assert!(context.cancellation.is_cancelled());
        assert_eq!(delegated.load(std::sync::atomic::Ordering::Acquire), 0);
        drop(guard);
        assert!(
            !service
                .active_remote_requests
                .lock()
                .unwrap()
                .contains_key(&context.request_id)
        );

        service
            .submit(ExplorerCommand::Cancel {
                request_id: explorer_common::RequestId::new(),
            })
            .expect("delegate unknown cancellation");
        assert_eq!(delegated.load(std::sync::atomic::Ordering::Acquire), 1);
    }

    #[test]
    fn transfer_progress_reporter_is_monotonic_degrades_unknown_and_rejects_late_callbacks() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(16);
        let context = explorer_model::RequestContext::new(
            explorer_model::TabId::new(),
            explorer_model::Generation::new(1),
        );
        let reporter = TransferProgressReporter::new(&sender, &context, 1, None);
        reporter.preparing();
        reporter.set_total_bytes(Some(100));
        reporter.start_item("payload.bin".to_owned());
        reporter
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last_emit = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_millis(201))
            .expect("test clock can move backwards");
        reporter.add_bytes(40);
        reporter.add_bytes(80);
        reporter.finish_item();
        reporter.finalizing();
        reporter.add_bytes(10);

        let events = receiver.try_iter().collect::<Vec<_>>();
        let progress = events
            .iter()
            .filter_map(|event| match event {
                ExplorerEvent::OperationProgress { progress, .. } => Some(progress),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            progress.first().expect("preflight progress").phase,
            TransferProgressPhase::Preparing
        );
        assert_eq!(progress.first().and_then(|value| value.total_bytes), None);
        assert!(progress.iter().take(3).all(|value| {
            value.phase == TransferProgressPhase::Preparing && value.completed_bytes == 0
        }));
        assert!(progress.iter().any(|value| {
            value.phase == TransferProgressPhase::Transferring && value.completed_bytes == 40
        }));
        assert_eq!(
            progress
                .iter()
                .filter(|value| value.phase == TransferProgressPhase::Transferring)
                .count(),
            2,
            "the first due byte update and forced item boundary are published; the rapid middle update is coalesced"
        );
        assert!(progress.windows(2).all(|pair| {
            pair[0].completed_bytes <= pair[1].completed_bytes
                && pair[0].completed_items <= pair[1].completed_items
        }));
        assert!(progress.iter().any(|value| value.completed_bytes == 40));
        assert!(
            progress
                .iter()
                .any(|value| { value.completed_bytes == 120 && value.total_bytes.is_none() })
        );
        let terminal_progress = progress.last().expect("finalizing progress flush");
        assert_eq!(terminal_progress.phase, TransferProgressPhase::Finalizing);
        assert_eq!(terminal_progress.completed_bytes, 120);
    }

    #[test]
    fn transfer_progress_reporter_heartbeats_latest_snapshot_every_two_hundred_ms() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(16);
        let context = explorer_model::RequestContext::new(
            explorer_model::TabId::new(),
            explorer_model::Generation::new(1),
        );
        let reporter = TransferProgressReporter::new(&sender, &context, 1, Some(1_000));
        reporter.start_item("payload.bin".to_owned());
        reporter.add_bytes(100);
        let first = receiver
            .recv_timeout(std::time::Duration::from_millis(50))
            .expect("initial item boundary");
        assert!(matches!(first, ExplorerEvent::OperationProgress { .. }));
        let heartbeat = receiver
            .recv_timeout(std::time::Duration::from_millis(350))
            .expect("200 ms heartbeat");
        let ExplorerEvent::OperationProgress { progress, .. } = heartbeat else {
            panic!("heartbeat must be progress")
        };
        assert_eq!(progress.completed_bytes, 100);
        assert_eq!(progress.phase, TransferProgressPhase::Transferring);
        reporter.close();
    }

    #[test]
    fn remote_external_drop_is_fail_closed_for_empty_invalid_and_unsupported_inputs() {
        assert!(
            prepare_remote_external_drop(Vec::new(), explorer_model::DragEffect::Copy).is_err()
        );
        assert!(
            prepare_remote_external_drop(
                vec![remote_location()],
                explorer_model::DragEffect::Copy,
            )
            .is_err()
        );
        for effect in [
            explorer_model::DragEffect::None,
            explorer_model::DragEffect::Link,
        ] {
            assert!(prepare_remote_external_drop(vec![local_item().location], effect).is_err());
        }
    }

    #[test]
    fn remote_drag_diagnostics_redact_credentials_but_keep_provider_reason() {
        let diagnostic = sanitise_remote_diagnostic(
            "SFTP permission denied password=hunter2 token=abc123 path=/home/linuxuser",
        );
        assert!(diagnostic.contains("SFTP permission denied"));
        assert!(diagnostic.contains("path=/home/linuxuser"));
        assert!(!diagnostic.contains("hunter2"));
        assert!(!diagnostic.contains("abc123"));
        assert_eq!(diagnostic.matches("[REDACTED]").count(), 2);
    }

    #[test]
    fn remote_external_drop_preserves_copy_and_move_semantics_for_every_source() {
        let fixture = tempfile::tempdir().unwrap();
        let first_path = fixture.path().join("first.txt");
        let second_path = fixture.path().join("second.txt");
        std::fs::write(&first_path, b"first").unwrap();
        std::fs::write(&second_path, b"second").unwrap();
        let first = LocationDescriptor::file_system(first_path);
        let second = LocationDescriptor::file_system(second_path);
        for (effect, expected_mode) in [
            (explorer_model::DragEffect::Copy, ClipboardMode::Copy),
            (explorer_model::DragEffect::Move, ClipboardMode::Cut),
        ] {
            let (items, mode) =
                prepare_remote_external_drop(vec![first.clone(), second.clone()], effect)
                    .expect("valid external file drop");
            assert_eq!(mode, expected_mode);
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].location, first);
            assert_eq!(items[1].location, second);
        }
    }

    #[test]
    fn remote_external_drop_accepts_and_preserves_dotfile_basename() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join(".tmp-full-meta.json");
        std::fs::write(&source, br#"[{"name":"fixture"}]"#).unwrap();
        let location = LocationDescriptor::file_system(source.clone());

        let (items, mode) =
            prepare_remote_external_drop(vec![location.clone()], explorer_model::DragEffect::Copy)
                .expect("an existing local dotfile is a valid external drop source");

        assert_eq!(mode, ClipboardMode::Copy);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].location, location);
        assert_eq!(source.file_name().unwrap(), ".tmp-full-meta.json");
    }

    #[test]
    fn remote_external_drop_rejects_missing_local_source_before_dispatch() {
        let fixture = tempfile::tempdir().unwrap();
        let missing = fixture.path().join("missing.json");
        assert!(
            prepare_remote_external_drop(
                vec![LocationDescriptor::file_system(missing)],
                explorer_model::DragEffect::Copy,
            )
            .is_err()
        );
    }

    struct DownloadProvider;

    #[derive(Clone, Debug)]
    struct UploadObservation {
        destination: explorer_model::VirtualLocationDescriptor,
        staged_path: std::path::PathBuf,
        bytes: Vec<u8>,
    }

    struct UploadProvider {
        provider_id: &'static str,
        fail_upload: bool,
        observations: Arc<Mutex<Vec<UploadObservation>>>,
    }

    struct DeleteProvider {
        deleted: Arc<Mutex<Vec<explorer_model::VirtualLocationDescriptor>>>,
        fail: bool,
    }

    impl RemoteProvider for DeleteProvider {
        fn provider_id(&self) -> &'static str {
            "adb"
        }

        fn list(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<Vec<RemoteEntry>> {
            Ok(Vec::new())
        }

        fn download(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &std::path::Path,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("unused download")
        }

        fn upload(
            &self,
            _: &std::path::Path,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("unused upload")
        }

        fn create_directory(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("unused create directory")
        }

        fn rename(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("unused rename")
        }

        fn delete(
            &self,
            location: &explorer_model::VirtualLocationDescriptor,
            recursive: bool,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            assert!(recursive);
            if self.fail {
                anyhow::bail!("fixture delete failure")
            }
            self.deleted.lock().unwrap().push(location.clone());
            Ok(())
        }
    }

    impl RemoteProvider for DownloadProvider {
        fn provider_id(&self) -> &'static str {
            "adb"
        }

        fn list(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<Vec<RemoteEntry>> {
            Ok(Vec::new())
        }

        fn download(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            local_destination: &std::path::Path,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            std::fs::write(local_destination, b"remote clipboard fixture")?;
            Ok(())
        }

        fn upload(
            &self,
            _: &std::path::Path,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("unused upload")
        }

        fn create_directory(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("unused create directory")
        }

        fn rename(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("unused rename")
        }

        fn delete(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: bool,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("copy must not delete its source")
        }
    }

    impl RemoteProvider for UploadProvider {
        fn provider_id(&self) -> &'static str {
            self.provider_id
        }

        fn list(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<Vec<RemoteEntry>> {
            Ok(Vec::new())
        }

        fn download(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &std::path::Path,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("destination provider must not download")
        }

        fn upload(
            &self,
            local_source: &std::path::Path,
            destination: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            self.observations.lock().unwrap().push(UploadObservation {
                destination: destination.clone(),
                staged_path: local_source.to_path_buf(),
                bytes: std::fs::read(local_source)?,
            });
            if self.fail_upload {
                anyhow::bail!("fixture upload failure")
            }
            Ok(())
        }

        fn create_directory(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("unused create directory")
        }

        fn rename(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::VirtualLocationDescriptor,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("unused rename")
        }

        fn delete(
            &self,
            _: &explorer_model::VirtualLocationDescriptor,
            _: bool,
            _: &explorer_model::CancellationToken,
        ) -> anyhow::Result<()> {
            anyhow::bail!("copy must not delete its destination")
        }
    }

    fn remote_location() -> LocationDescriptor {
        LocationDescriptor::Virtual(explorer_model::VirtualLocationDescriptor {
            provider_id: "adb".to_owned(),
            public_authority: Some("HA245TSY".to_owned()),
            container_identity: [7; 16],
            container_generation: 1,
            entry_id: None,
            provider_entry_key: None,
            components: vec!["data".to_owned()],
        })
    }

    fn local_item() -> ItemDescriptor {
        ItemDescriptor {
            id: explorer_model::ShellItemId::from_provider_bytes([3; 8]).unwrap(),
            location: LocationDescriptor::file_system(r"C:\Users\fixture\Downloads\local.txt"),
        }
    }

    fn virtual_destination(provider_id: &str) -> LocationDescriptor {
        LocationDescriptor::Virtual(explorer_model::VirtualLocationDescriptor {
            provider_id: provider_id.to_owned(),
            public_authority: Some("destination".to_owned()),
            container_identity: [8; 16],
            container_generation: 1,
            entry_id: None,
            provider_entry_key: None,
            components: vec!["incoming".to_owned()],
        })
    }

    fn wait_for_operation(
        service: &RemoteExplorerService,
        expected_context: &explorer_model::RequestContext,
    ) -> OperationTerminal {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if let Some(ExplorerEvent::OperationFinished { context, outcome }) =
                service.try_recv().unwrap()
                && context == *expected_context
            {
                return outcome;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "paste terminal timeout"
            );
            std::thread::yield_now();
        }
    }

    struct TelemetryService;

    impl ExplorerService for TelemetryService {
        fn submit(&self, _command: ExplorerCommand) -> Result<(), ExplorerServiceError> {
            Ok(())
        }

        fn try_recv(&self) -> Result<Option<ExplorerEvent>, ExplorerServiceError> {
            Ok(None)
        }

        fn cache_telemetry_snapshot(&self) -> explorer_model::CacheTelemetrySnapshotV1 {
            explorer_model::CacheTelemetrySnapshotV1::new(vec![
                explorer_model::CacheTelemetryEntryV1 {
                    id: explorer_model::CacheTelemetryIdV1::MftServiceLru,
                    category: explorer_model::CacheTelemetryCategoryV1::MftService,
                    availability: explorer_model::CacheTelemetryAvailabilityV1::Available(
                        explorer_model::CacheTelemetryValueV1 {
                            bytes: 41,
                            limit_bytes: Some(512),
                            entry_count: 3,
                            counters: None,
                        },
                    ),
                },
            ])
            .unwrap()
        }
    }

    #[test]
    fn remote_decorator_forwards_local_cache_telemetry() {
        let service = RemoteExplorerService::new(
            Arc::new(TelemetryService),
            Arc::new(RemoteProviderRegistry::default()),
        );
        let snapshot = service.cache_telemetry_snapshot();
        let entry = snapshot
            .entry(explorer_model::CacheTelemetryIdV1::MftServiceLru)
            .unwrap();
        assert!(matches!(
            entry.availability,
            explorer_model::CacheTelemetryAvailabilityV1::Available(value)
                if value.bytes == 41 && value.entry_count == 3
        ));
    }

    #[test]
    fn remote_decorator_forwards_local_context_menu_preparation() {
        #[derive(Default)]
        struct ContextMenuRecorder(Mutex<Option<explorer_model::ContextMenuRequest>>);

        impl ExplorerService for ContextMenuRecorder {
            fn submit(&self, _command: ExplorerCommand) -> Result<(), ExplorerServiceError> {
                Ok(())
            }

            fn try_recv(&self) -> Result<Option<ExplorerEvent>, ExplorerServiceError> {
                Ok(None)
            }

            fn prepare_context_menu(&self, request: explorer_model::ContextMenuRequest) {
                *self.0.lock().unwrap() = Some(request);
            }
        }

        let inner = Arc::new(ContextMenuRecorder::default());
        let service = RemoteExplorerService::new(
            inner.clone(),
            Arc::new(RemoteProviderRegistry::default()),
        );
        let request = explorer_model::ContextMenuRequest {
            target: explorer_model::ShellContextMenuTarget::Background {
                parent: LocationDescriptor::file_system("C:\\test-folder"),
            },
            owner_window: 42,
            point: explorer_model::MenuPoint { x: 200, y: 300 },
            keyboard_invoked: false,
            invocation_profile: explorer_model::ContextMenuInvocationProfile::Explorer,
            color_scheme: explorer_model::ContextMenuColorScheme::Dark,
            immersive_native_context_menus: true,
            paste_available: true,
            open_file_location: false,
            close_lock_owners: false,
            requested_verb: None,
            deadline_ms: 2_000,
        };
        service.prepare_context_menu(request.clone());
        assert_eq!(*inner.0.lock().unwrap(), Some(request));
    }

    #[test]
    fn remote_drag_move_deletes_only_after_successful_drop_completion() {
        let deleted = Arc::new(Mutex::new(Vec::new()));
        let mut providers = RemoteProviderRegistry::default();
        providers
            .register(Arc::new(DeleteProvider {
                deleted: Arc::clone(&deleted),
                fail: false,
            }))
            .unwrap();
        let item = ItemDescriptor {
            id: explorer_model::ShellItemId::from_provider_bytes([9; 8]).unwrap(),
            location: remote_location(),
        };
        assert_eq!(
            delete_remote_drag_sources(
                &providers,
                vec![item],
                &explorer_model::CancellationToken::new(),
            ),
            OperationTerminal::Finished
        );
        assert_eq!(deleted.lock().unwrap().len(), 1);
    }

    #[test]
    fn remote_drag_move_delete_failure_is_partial_and_diagnostic() {
        let mut providers = RemoteProviderRegistry::default();
        providers
            .register(Arc::new(DeleteProvider {
                deleted: Arc::new(Mutex::new(Vec::new())),
                fail: true,
            }))
            .unwrap();
        let terminal = delete_remote_drag_sources(
            &providers,
            vec![ItemDescriptor {
                id: explorer_model::ShellItemId::from_provider_bytes([9; 8]).unwrap(),
                location: remote_location(),
            }],
            &explorer_model::CancellationToken::new(),
        );
        let OperationTerminal::Partial { outcomes } = terminal else {
            panic!("delete failure must be partial")
        };
        assert!(matches!(
            outcomes.as_slice(),
            [OperationItemOutcome {
                result: OperationItemResult::Failed(error),
                ..
            }] if error.operation == "remote drag move cleanup"
        ));
    }

    #[test]
    fn local_copy_or_cut_invalidates_stale_remote_clipboard_and_staging() {
        for request in [
            DataTransferRequest::Copy {
                items: vec![local_item()],
            },
            DataTransferRequest::Cut {
                items: vec![local_item()],
            },
        ] {
            let service = RemoteExplorerService::new(
                Arc::new(TelemetryService),
                Arc::new(RemoteProviderRegistry::default()),
            );
            *service.clipboard.lock().unwrap() = Some(RemoteClipboard {
                mode: ClipboardMode::Cut,
                items: vec![ItemDescriptor {
                    id: explorer_model::ShellItemId::from_provider_bytes([9; 8]).unwrap(),
                    location: remote_location(),
                }],
                token: [5; 32],
                native_sequence_at_capture: crate::shell::native_clipboard_sequence(),
            });
            *service.clipboard_staging.lock().unwrap() = Some(tempfile::tempdir().unwrap());
            let context = explorer_model::RequestContext::new(
                explorer_model::TabId::new(),
                explorer_model::Generation::new(1),
            );

            service
                .submit(ExplorerCommand::DataTransfer { context, request })
                .unwrap();

            assert!(service.clipboard.lock().unwrap().is_none());
            assert!(service.clipboard_staging.lock().unwrap().is_none());
        }
    }

    #[test]
    fn remote_copy_survives_unsupported_native_observation_until_external_replacement() {
        let item = ItemDescriptor {
            id: explorer_model::ShellItemId::from_provider_bytes([9; 8]).unwrap(),
            location: remote_location(),
        };
        let internal = RemoteClipboard {
            mode: ClipboardMode::Copy,
            items: vec![item.clone()],
            token: [5; 32],
            native_sequence_at_capture: 42,
        };
        let unsupported = ClipboardState::Unsupported {
            error: remote_error("clipboard inspection", "not files", "no CF_HDROP"),
            generation: 8,
        };
        let projected = project_remote_clipboard_state(unsupported.clone(), Some(&internal), 42);
        assert!(
            matches!(projected, ClipboardState::Owned { items, generation: 8, .. } if items == vec![item])
        );
        assert_eq!(
            project_remote_clipboard_state(unsupported.clone(), Some(&internal), 43),
            unsupported
        );
        let empty = ClipboardState::None { generation: 9 };
        assert!(matches!(
            project_remote_clipboard_state(empty, Some(&internal), 42),
            ClipboardState::Owned { .. }
        ));
    }

    #[test]
    fn remote_copy_keeps_internal_token_authority() {
        let service = RemoteExplorerService::new(
            Arc::new(TelemetryService),
            Arc::new(RemoteProviderRegistry::default()),
        );
        let context = explorer_model::RequestContext::new(
            explorer_model::TabId::new(),
            explorer_model::Generation::new(1),
        );
        service
            .submit(ExplorerCommand::DataTransfer {
                context,
                request: DataTransferRequest::Copy {
                    items: vec![ItemDescriptor {
                        id: explorer_model::ShellItemId::from_provider_bytes([9; 8]).unwrap(),
                        location: remote_location(),
                    }],
                },
            })
            .unwrap();
        assert!(service.clipboard.lock().unwrap().is_some());
    }

    #[test]
    fn external_native_clipboard_replaces_stale_remote_sources() {
        let external = local_item();
        let internal_item = ItemDescriptor {
            id: explorer_model::ShellItemId::from_provider_bytes([9; 8]).unwrap(),
            location: remote_location(),
        };
        let (items, mode) = select_remote_paste_sources(
            Some((vec![external.clone()], ClipboardMode::Copy, None)),
            Some(RemoteClipboard {
                mode: ClipboardMode::Cut,
                items: vec![internal_item],
                token: [5; 32],
                native_sequence_at_capture: 40,
            }),
            41,
        );
        assert_eq!(items, vec![external]);
        assert_eq!(mode, ClipboardMode::Copy);
    }

    #[test]
    fn matching_remote_token_or_unchanged_sequence_keeps_internal_sources() {
        let internal_item = ItemDescriptor {
            id: explorer_model::ShellItemId::from_provider_bytes([9; 8]).unwrap(),
            location: remote_location(),
        };
        for (native, current_sequence) in [
            (
                Some((vec![local_item()], ClipboardMode::Copy, Some([5; 32]))),
                41,
            ),
            (None, 40),
        ] {
            let (items, mode) = select_remote_paste_sources(
                native,
                Some(RemoteClipboard {
                    mode: ClipboardMode::Cut,
                    items: vec![internal_item.clone()],
                    token: [5; 32],
                    native_sequence_at_capture: 40,
                }),
                current_sequence,
            );
            assert_eq!(items, vec![internal_item.clone()]);
            assert_eq!(mode, ClipboardMode::Cut);
        }
    }

    #[test]
    fn non_file_clipboard_after_remote_copy_does_not_reuse_stale_sources() {
        let (items, mode) = select_remote_paste_sources(
            None,
            Some(RemoteClipboard {
                mode: ClipboardMode::Copy,
                items: vec![ItemDescriptor {
                    id: explorer_model::ShellItemId::from_provider_bytes([9; 8]).unwrap(),
                    location: remote_location(),
                }],
                token: [5; 32],
                native_sequence_at_capture: 40,
            }),
            41,
        );
        assert!(items.is_empty());
        assert_eq!(mode, ClipboardMode::Copy);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows path/platform semantics; Linux port tracked in docs/linux")]
    fn remote_copy_immediately_pastes_through_internal_clipboard_to_local_folder() {
        let _clipboard_guard = REMOTE_FILE_CLIPBOARD_TEST_LOCK.lock().unwrap();
        let mut providers = RemoteProviderRegistry::default();
        providers.register(Arc::new(DownloadProvider)).unwrap();
        let service = RemoteExplorerService::new(Arc::new(TelemetryService), Arc::new(providers));
        let item = ItemDescriptor {
            id: explorer_model::ShellItemId::from_provider_bytes([9; 8]).unwrap(),
            location: remote_location(),
        };
        service
            .submit(ExplorerCommand::DataTransfer {
                context: explorer_model::RequestContext::new(
                    explorer_model::TabId::new(),
                    explorer_model::Generation::new(1),
                ),
                request: DataTransferRequest::Copy { items: vec![item] },
            })
            .unwrap();

        let destination = tempfile::tempdir().unwrap();
        let paste_context = explorer_model::RequestContext::new(
            explorer_model::TabId::new(),
            explorer_model::Generation::new(1),
        );
        service
            .submit(ExplorerCommand::DataTransfer {
                context: paste_context.clone(),
                request: DataTransferRequest::Paste {
                    destination: LocationDescriptor::file_system(destination.path()),
                    conflict: explorer_model::ConflictDecision::Prompt,
                },
            })
            .unwrap();

        let terminal = wait_for_operation(&service, &paste_context);
        assert_eq!(terminal, OperationTerminal::Finished);
        assert_eq!(
            std::fs::read(destination.path().join("data")).unwrap(),
            b"remote clipboard fixture"
        );
        assert!(service.clipboard.lock().unwrap().is_some());
        wait_for_clipboard_publication(&service);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows path/platform semantics; Linux port tracked in docs/linux")]
    fn adb_clipboard_pastes_to_sftp_and_other_registered_virtual_providers() {
        let _clipboard_guard = REMOTE_FILE_CLIPBOARD_TEST_LOCK.lock().unwrap();
        for provider_id in ["sftp", "archive"] {
            let observations = Arc::new(Mutex::new(Vec::new()));
            let mut providers = RemoteProviderRegistry::default();
            providers.register(Arc::new(DownloadProvider)).unwrap();
            providers
                .register(Arc::new(UploadProvider {
                    provider_id,
                    fail_upload: false,
                    observations: Arc::clone(&observations),
                }))
                .unwrap();
            let service =
                RemoteExplorerService::new(Arc::new(TelemetryService), Arc::new(providers));
            service
                .submit(ExplorerCommand::DataTransfer {
                    context: explorer_model::RequestContext::new(
                        explorer_model::TabId::new(),
                        explorer_model::Generation::new(1),
                    ),
                    request: DataTransferRequest::Copy {
                        items: vec![ItemDescriptor {
                            id: explorer_model::ShellItemId::from_provider_bytes([9; 8]).unwrap(),
                            location: remote_location(),
                        }],
                    },
                })
                .unwrap();
            let paste_context = explorer_model::RequestContext::new(
                explorer_model::TabId::new(),
                explorer_model::Generation::new(1),
            );
            let destination = virtual_destination(provider_id);
            service
                .submit(ExplorerCommand::DataTransfer {
                    context: paste_context.clone(),
                    request: DataTransferRequest::Paste {
                        destination: destination.clone(),
                        conflict: explorer_model::ConflictDecision::Prompt,
                    },
                })
                .unwrap();

            assert_eq!(
                wait_for_operation(&service, &paste_context),
                OperationTerminal::Finished
            );
            let observations = observations.lock().unwrap();
            assert_eq!(observations.len(), 1);
            assert_eq!(
                LocationDescriptor::Virtual(observations[0].destination.clone()),
                destination
            );
            assert_eq!(observations[0].bytes, b"remote clipboard fixture");
            wait_for_clipboard_publication(&service);
            assert!(!observations[0].staged_path.exists());
        }
    }

    #[test]
    fn explorer_external_drop_uploads_to_sftp_through_remote_route() {
        let observations = Arc::new(Mutex::new(Vec::new()));
        let mut providers = RemoteProviderRegistry::default();
        providers
            .register(Arc::new(UploadProvider {
                provider_id: "sftp",
                fail_upload: false,
                observations: Arc::clone(&observations),
            }))
            .unwrap();
        let service = RemoteExplorerService::new(Arc::new(TelemetryService), Arc::new(providers));
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("external-drop.txt");
        std::fs::write(&source, b"external drop fixture").unwrap();
        let context = explorer_model::RequestContext::new(
            explorer_model::TabId::new(),
            explorer_model::Generation::new(1),
        );
        service
            .submit(ExplorerCommand::DataTransfer {
                context: context.clone(),
                request: DataTransferRequest::DropExternal {
                    sources: vec![LocationDescriptor::file_system(&source)],
                    destination: virtual_destination("sftp"),
                    effect: explorer_model::DragEffect::Copy,
                    conflict: explorer_model::ConflictDecision::Prompt,
                },
            })
            .unwrap();
        assert_eq!(
            wait_for_operation(&service, &context),
            OperationTerminal::Finished
        );
        let observations = observations.lock().unwrap();
        assert_eq!(observations.len(), 1);
        assert_eq!(observations[0].bytes, b"external drop fixture");
        assert!(source.exists(), "copy drop must retain its local source");
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows path/platform semantics; Linux port tracked in docs/linux")]
    fn failed_virtual_upload_keeps_copy_clipboard_and_cleans_staging() {
        let _clipboard_guard = REMOTE_FILE_CLIPBOARD_TEST_LOCK.lock().unwrap();
        let observations = Arc::new(Mutex::new(Vec::new()));
        let mut providers = RemoteProviderRegistry::default();
        providers.register(Arc::new(DownloadProvider)).unwrap();
        providers
            .register(Arc::new(UploadProvider {
                provider_id: "archive",
                fail_upload: true,
                observations: Arc::clone(&observations),
            }))
            .unwrap();
        let service = RemoteExplorerService::new(Arc::new(TelemetryService), Arc::new(providers));
        service
            .submit(ExplorerCommand::DataTransfer {
                context: explorer_model::RequestContext::new(
                    explorer_model::TabId::new(),
                    explorer_model::Generation::new(1),
                ),
                request: DataTransferRequest::Copy {
                    items: vec![ItemDescriptor {
                        id: explorer_model::ShellItemId::from_provider_bytes([9; 8]).unwrap(),
                        location: remote_location(),
                    }],
                },
            })
            .unwrap();
        let paste_context = explorer_model::RequestContext::new(
            explorer_model::TabId::new(),
            explorer_model::Generation::new(1),
        );
        service
            .submit(ExplorerCommand::DataTransfer {
                context: paste_context.clone(),
                request: DataTransferRequest::Paste {
                    destination: virtual_destination("archive"),
                    conflict: explorer_model::ConflictDecision::Prompt,
                },
            })
            .unwrap();

        let terminal = wait_for_operation(&service, &paste_context);
        let OperationTerminal::Partial { outcomes } = terminal else {
            panic!("failed upload must produce item outcomes")
        };
        let [
            OperationItemOutcome {
                item: Some(item),
                destination: Some(destination),
                result: OperationItemResult::Failed(error),
            },
        ] = outcomes.as_slice()
        else {
            panic!("failed upload must retain its item and destination")
        };
        assert_eq!(item.location, remote_location());
        assert_eq!(*destination, virtual_destination("archive"));
        assert_eq!(error.operation, "transfer-upload");
        assert!(error.user_message.contains("fixture upload failure"));
        assert!(
            !error
                .user_message
                .contains("A file could not be transferred")
        );
        assert!(service.clipboard.lock().unwrap().is_some());
        let observations = observations.lock().unwrap();
        assert_eq!(observations.len(), 1);
        assert!(!observations[0].staged_path.exists());
        wait_for_clipboard_publication(&service);
    }

    #[test]
    fn remote_shell_icon_uses_fallback_without_entering_local_shell_service() {
        let service = RemoteExplorerService::new(
            Arc::new(TelemetryService),
            Arc::new(RemoteProviderRegistry::default()),
        );
        let context = explorer_model::RequestContext::new(
            explorer_model::TabId::new(),
            explorer_model::Generation::new(1),
        );
        let key = explorer_model::ShellIconKey {
            item_id: None,
            location: remote_location(),
            size_bucket: 20,
            dpi: 96,
            theme: explorer_model::ShellIconTheme::Light,
            association_generation: 0,
            overlay_generation: 0,
        };

        service
            .submit(ExplorerCommand::LoadShellIcon {
                context: context.clone(),
                key: key.clone(),
            })
            .unwrap();

        assert!(matches!(
            service.try_recv().unwrap(),
            Some(ExplorerEvent::ShellIconFailed {
                context: event_context,
                key: event_key,
                reason: explorer_model::ShellIconFallbackReason::UnsupportedItem,
            }) if event_context == context && event_key == key
        ));
    }

    #[test]
    fn remote_entry_kinds_drive_rows_and_child_container_filtering() {
        let kinds = [
            (RemoteEntryKind::File, false, "File"),
            (RemoteEntryKind::Directory, true, "Remote folder"),
            (RemoteEntryKind::FileSymlink, false, "File link"),
            (
                RemoteEntryKind::DirectorySymlink,
                true,
                "Remote folder link",
            ),
            (RemoteEntryKind::BrokenSymlink, false, "Broken remote link"),
            (
                RemoteEntryKind::CircularSymlink,
                false,
                "Circular remote link",
            ),
        ];

        for (index, (kind, is_container, type_display)) in kinds.into_iter().enumerate() {
            let mut location = remote_location();
            let LocationDescriptor::Virtual(remote) = &mut location else {
                unreachable!();
            };
            remote.components.push(format!("entry-{index}"));
            let remote_entry = RemoteEntry {
                name: format!("entry-{index}"),
                location: location.clone(),
                kind,
                size: Some(12),
                unix_mode: Some(0o100644),
                modified_unix_seconds: None,
            };
            let row = remote_file_entry(remote_entry.clone()).expect("row identity");
            assert_eq!(row.location, location);
            assert_eq!(row.is_container, is_container);
            assert_eq!(row.metadata.type_display.as_deref(), Some(type_display));
            assert_eq!(
                remote_child_container(remote_entry).is_some(),
                is_container,
                "child menus must share the row container decision for {kind:?}",
            );
        }
    }

    #[test]
    fn remote_row_constructors_classify_names_without_changing_kind_semantics() {
        let cases = [
            ("report.txt", RemoteEntryKind::File, false, "TXT File"),
            ("backup.tar.gz", RemoteEntryKind::File, false, "TAR.GZ File"),
            ("firmware.bin.gz", RemoteEntryKind::File, false, "GZ File"),
            (
                ".bash_logout",
                RemoteEntryKind::File,
                false,
                "Bash Logout Setting File",
            ),
            ("README", RemoteEntryKind::File, false, "File"),
            (
                "notes.txt",
                RemoteEntryKind::FileSymlink,
                false,
                "TXT File link",
            ),
            (
                "folder.txt",
                RemoteEntryKind::Directory,
                true,
                "Remote folder",
            ),
            (
                "folder.txt",
                RemoteEntryKind::DirectorySymlink,
                true,
                "Remote folder link",
            ),
            (
                "broken.txt",
                RemoteEntryKind::BrokenSymlink,
                false,
                "Broken remote link",
            ),
            (
                "cycle.txt",
                RemoteEntryKind::CircularSymlink,
                false,
                "Circular remote link",
            ),
        ];

        for (index, (name, kind, is_container, type_display)) in cases.into_iter().enumerate() {
            let mut location = remote_location();
            let LocationDescriptor::Virtual(remote) = &mut location else {
                unreachable!();
            };
            remote.components.push(name.to_owned());

            let listed = remote_file_entry(RemoteEntry {
                name: name.to_owned(),
                location: location.clone(),
                kind,
                size: Some(index as u64),
                unix_mode: Some(0o100644),
                modified_unix_seconds: None,
            })
            .expect("listed row identity");
            assert_eq!(listed.is_container, is_container, "listed {name}");
            assert_eq!(
                listed.metadata.type_display.as_deref(),
                Some(type_display),
                "listed {name}"
            );

            let metadata = remote_metadata_file_entry(RemoteMetadata {
                location,
                kind,
                size: Some(index as u64),
                unix_mode: Some(0o100644),
                modified_unix_seconds: Some(1),
            })
            .expect("metadata row identity");
            assert_eq!(metadata.is_container, is_container, "metadata {name}");
            assert_eq!(
                metadata.metadata.type_display.as_deref(),
                Some(type_display),
                "metadata {name}"
            );
        }
    }

    #[test]
    fn wsl_distribution_names_are_trimmed_sorted_and_deduped() {
        let profiles = wsl_navigation_distributions_from_names([
            " Ubuntu-24.04 ".to_owned(),
            String::new(),
            "alpine".to_owned(),
            "Ubuntu-24.04".to_owned(),
            "   ".to_owned(),
        ]);
        assert_eq!(
            profiles
                .iter()
                .map(|profile| profile.name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpine", "Ubuntu-24.04"]
        );
        assert!(profiles.iter().all(|profile| profile.available));
        assert_eq!(profiles[1].label, "Ubuntu-24.04");
    }

    #[cfg(windows)]
    #[test]
    fn live_lxss_registry_reports_installed_ubuntu() {
        let names = lxss_distribution_names();
        assert!(
            names
                .iter()
                .any(|name| name.eq_ignore_ascii_case("Ubuntu-24.04")),
            "expected Ubuntu-24.04 in Lxss registry, got {names:?}"
        );
        let profiles = discover_wsl_navigation_distributions();
        assert!(
            profiles
                .iter()
                .any(|profile| profile.name.eq_ignore_ascii_case("Ubuntu-24.04"))
        );
        explorer_ui::navigation_pane::configure_wsl_navigation_distributions(profiles);
        let items = explorer_ui::navigation_pane::windows_navigation_items(
            explorer_i18n::Catalog::new(explorer_i18n::AppLocale::ZhTw),
        );
        let linux = items
            .iter()
            .find(|item| item.id == "linux")
            .expect("Linux navigation row");
        assert_eq!(linux.label, "Linux");
        assert_eq!(
            linux.location,
            Some(LocationDescriptor::ParsingName(
                explorer_ui::navigation_pane::LINUX_NAMESPACE.to_owned()
            ))
        );
        let distro = items
            .iter()
            .find(|item| item.id == "linux-distro-Ubuntu-24.04")
            .expect("Ubuntu-24.04 navigation row");
        assert_eq!(distro.depth, 1);
        assert_eq!(
            distro.location,
            Some(LocationDescriptor::file_system(
                r"\\wsl.localhost\Ubuntu-24.04\"
            ))
        );
        explorer_ui::navigation_pane::configure_wsl_navigation_distributions(Vec::new());
    }

    #[test]
    fn mount_points2_and_domain_credential_hosts_parse_unc_servers() {
        assert_eq!(
            mount_points2_host("##122.116.110.30#Multimedia"),
            Some("122.116.110.30".to_owned())
        );
        assert_eq!(
            mount_points2_host("##fileserver#share"),
            Some("fileserver".to_owned())
        );
        assert_eq!(mount_points2_host("{GUID}"), None);
        assert_eq!(
            domain_credential_host("122.116.110.30"),
            Some("122.116.110.30".to_owned())
        );
        assert_eq!(
            domain_credential_host("Domain:target=nas"),
            Some("nas".to_owned())
        );
        assert_eq!(domain_credential_host("TERMSRV/office-pc"), None);
        assert_eq!(domain_credential_host("MicrosoftAccount:target=user"), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_login_blank_user_name_takes_the_suggested_one() {
        use super::linux_login::{parse_forms_output, resolve_login};
        // A blank first field still yields both fields.
        let (user, password) = parse_forms_output("\u{1f}se-test\n").unwrap();
        assert_eq!((user.as_str(), password.as_str()), ("", "se-test"));
        assert_eq!(
            resolve_login(&user, password, "se"),
            Ok(("se".to_owned(), "se-test".to_owned()))
        );
        assert_eq!(
            resolve_login("  other ", "pw".to_owned(), "se"),
            Ok(("other".to_owned(), "pw".to_owned()))
        );
        assert!(resolve_login("", "pw".to_owned(), " ").is_err());
        assert!(resolve_login("se", String::new(), "se").is_err());
        // A password may contain anything but the separator, including trailing spaces.
        assert_eq!(
            parse_forms_output("u\u{1f}p w \n"),
            Some(("u".to_owned(), "p w ".to_owned()))
        );
        assert_eq!(parse_forms_output("no separator\n"), None);
    }
}
