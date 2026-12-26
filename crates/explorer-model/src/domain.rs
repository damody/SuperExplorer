//! Typed identities and request correlation shared by pure Explorer state.

use std::{
    collections::HashMap,
    fmt,
    mem::size_of,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use explorer_common::{RequestDeadline, RequestId, log_isolated_panic};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use uuid::Uuid;

/// Stable identity of one tab for the lifetime of an application session.
#[derive(Clone, Copy, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct TabId(Uuid);

impl TabId {
    /// Allocates a new opaque tab identity.
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for TabId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for TabId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("TabId").field(&self.0).finish()
    }
}

/// Monotonic request generation owned by one tab.
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize,
)]
pub struct Generation(u64);

impl Generation {
    /// Creates a generation from a persisted or test value.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the numeric generation for protocol serialization.
    pub const fn value(self) -> u64 {
        self.0
    }

    /// Advances the generation, returning `None` instead of wrapping stale work into validity.
    pub const fn checked_next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }
}

/// Provider-defined stable identity for a Shell item.
///
/// The bytes are shared: identities are cloned into cache keys, selections and event handlers
/// for every visible row of every frame, so a clone must not copy them.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct ShellItemId(Arc<[u8]>);

impl Serialize for ShellItemId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_newtype_struct("ShellItemId", &*self.0)
    }
}

impl<'de> Deserialize<'de> for ShellItemId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename = "ShellItemId")]
        struct Owned(Vec<u8>);
        Owned::deserialize(deserializer).map(|owned| Self(owned.0.into()))
    }
}

impl ShellItemId {
    /// Creates an identity from non-empty opaque provider bytes.
    pub fn from_provider_bytes(bytes: impl Into<Vec<u8>>) -> Option<Self> {
        let bytes = bytes.into();
        (!bytes.is_empty()).then(|| Self(bytes.into()))
    }

    /// Returns opaque bytes for the owning provider boundary.
    pub fn provider_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for ShellItemId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ShellItemId")
            .field("opaque_byte_count", &self.0.len())
            .finish()
    }
}

/// Maximum encoded payload accepted for one reconstructible location descriptor.
pub const MAX_LOCATION_DESCRIPTOR_BYTES: usize = 64 * 1024;

/// Project-owned roots that are resolved before calling the Windows Shell adapter.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum SyntheticRoot {
    Home,
    QuickAccess,
    Favorites,
}

impl SyntheticRoot {
    const HOME_NAME: &'static str = "super-explorer:home";
    const QUICK_ACCESS_NAME: &'static str = "super-explorer:quick-access";
    const FAVORITES_NAME: &'static str = "super-explorer:favorites";

    const fn parsing_name(self) -> &'static str {
        match self {
            Self::Home => Self::HOME_NAME,
            Self::QuickAccess => Self::QUICK_ACCESS_NAME,
            Self::Favorites => Self::FAVORITES_NAME,
        }
    }

    fn from_parsing_name(value: &str) -> Option<Self> {
        match value {
            Self::HOME_NAME => Some(Self::Home),
            Self::QUICK_ACCESS_NAME => Some(Self::QuickAccess),
            Self::FAVORITES_NAME => Some(Self::Favorites),
            _ => None,
        }
    }
}

/// Resolvable location data; it is a descriptor and never an item identity.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VirtualLocationDescriptor {
    pub provider_id: String,
    /// Non-secret public device serial or saved profile alias used only to reconstruct a URI.
    /// Older extension/session descriptors omit it and remain valid.
    #[serde(default)]
    pub public_authority: Option<String>,
    pub container_identity: [u8; 16],
    pub container_generation: u64,
    pub entry_id: Option<u64>,
    /// Provider-owned opaque id (Google Drive file id). Older descriptors omit it.
    #[serde(default)]
    pub provider_entry_key: Option<String>,
    pub components: Vec<String>,
}

#[derive(Clone, Eq, Hash, PartialEq, Serialize)]
pub enum LocationDescriptor {
    /// A local or UNC filesystem path.
    FileSystem(PathBuf),
    /// Opaque provider data for a non-path Shell namespace location.
    ShellNamespace(Vec<u8>),
    /// A canonical Shell parsing name such as `shell:Downloads`.
    ParsingName(String),
    /// A `KNOWNFOLDERID` encoded in its canonical big-endian UUID representation.
    KnownFolder([u8; 16]),
    /// A host-resolved entry inside one generation of an opaque virtual container.
    Virtual(VirtualLocationDescriptor),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FileSystemKind {
    Local,
    Adb,
    Sftp,
    Ftp,
    Gdrive,
    Wsl,
}

/// Windows File Explorer Linux namespace used for WSL distro roots.
pub const LINUX_NAMESPACE: &str = "shell:::{B2B4A4D1-2754-4140-A2EB-9A76D9D7CDC6}";

/// Returns the WSL distribution name for `\\wsl.localhost\<name>\...` or `\\wsl$\<name>\...`.
pub fn wsl_unc_distribution_name(path: &Path) -> Option<String> {
    parse_wsl_unc(path).map(|(name, _)| name)
}

/// True when `path` is a WSL distro root (`\\wsl.localhost\Ubuntu-24.04\` / `\\wsl$\Ubuntu-24.04\`).
pub fn is_wsl_distribution_root_path(path: &Path) -> bool {
    parse_wsl_unc(path).is_some_and(|(_, is_root)| is_root)
}

pub fn is_wsl_unc_path(path: &Path) -> bool {
    parse_wsl_unc(path).is_some()
}

/// Splits `\\server\share\folder` into `["server", "share", "folder"]`.
///
/// Host-only paths (`\\server` / `\\server\`) yield a single component. Device
/// paths (`\\.\`, `\\?\` except `\\?\UNC\`) and empty `\\` return `None`.
pub fn network_unc_parts(path: &Path) -> Option<Vec<String>> {
    if !has_unc_prefix(path) {
        return None;
    }
    let value = path.to_string_lossy().replace('/', r"\");
    let rest = if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
        rest
    } else if let Some(rest) = value.strip_prefix(r"\\") {
        if rest.starts_with('?') || rest.starts_with('.') {
            return None;
        }
        rest
    } else {
        return None;
    };
    let parts = rest
        .split('\\')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    (!parts.is_empty()).then_some(parts)
}

/// Whether `path` starts with two separators, the shape every UNC path has. Asked for each
/// visible row of each frame, so ordinary drive paths are turned away without copying them.
fn has_unc_prefix(path: &Path) -> bool {
    matches!(
        path.as_os_str().as_encoded_bytes(),
        [b'\\' | b'/', b'\\' | b'/', ..]
    )
}

fn parse_wsl_unc(path: &Path) -> Option<(String, bool)> {
    if !has_unc_prefix(path) {
        return None;
    }
    let value = path.to_string_lossy().replace('/', r"\");
    let rest = value.strip_prefix(r"\\")?;
    let parts = rest
        .split('\\')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let server = *parts.first()?;
    let distro = *parts.get(1)?;
    if !(server.eq_ignore_ascii_case("wsl.localhost") || server.eq_ignore_ascii_case("wsl$")) {
        return None;
    }
    Some((distro.to_owned(), parts.len() == 2))
}

impl LocationDescriptor {
    /// Returns complete user-editable text without resolving or touching the target.
    pub fn editable_text(&self) -> String {
        match self {
            Self::FileSystem(path) => path.to_string_lossy().into_owned(),
            Self::ParsingName(name) => name.clone(),
            Self::ShellNamespace(_) | Self::KnownFolder(_) => String::new(),
            Self::Virtual(location) => {
                let authority = location.public_authority.as_deref().unwrap_or_default();
                let suffix = location.components.join("/");
                if authority.is_empty() {
                    if suffix.is_empty() {
                        format!("{}://", location.provider_id)
                    } else {
                        format!("{}:///{suffix}", location.provider_id)
                    }
                } else if suffix.is_empty() {
                    format!("{}://{authority}", location.provider_id)
                } else {
                    format!("{}://{authority}/{suffix}", location.provider_id)
                }
            }
        }
    }

    pub fn file_system_kind(&self) -> Option<FileSystemKind> {
        match self {
            Self::FileSystem(path) if is_wsl_unc_path(path) => Some(FileSystemKind::Wsl),
            Self::FileSystem(_) => Some(FileSystemKind::Local),
            Self::ParsingName(name) if name.eq_ignore_ascii_case(LINUX_NAMESPACE) => {
                Some(FileSystemKind::Wsl)
            }
            Self::Virtual(location) if location.provider_id == "adb" => Some(FileSystemKind::Adb),
            Self::Virtual(location) if location.provider_id == "sftp" => Some(FileSystemKind::Sftp),
            Self::Virtual(location) if location.provider_id == "ftp" => Some(FileSystemKind::Ftp),
            Self::Virtual(location) if location.provider_id == "gdrive" => {
                Some(FileSystemKind::Gdrive)
            }
            _ => None,
        }
    }
    /// Creates a filesystem descriptor without resolving or touching the path.
    pub fn file_system(path: impl Into<PathBuf>) -> Self {
        Self::FileSystem(path.into())
    }

    /// Creates a validated filesystem descriptor for an external or persistence boundary.
    ///
    /// # Errors
    ///
    /// Returns an error when the path is empty or exceeds the descriptor byte limit.
    pub fn try_file_system(
        path: impl Into<PathBuf>,
    ) -> Result<Self, LocationDescriptorValidationError> {
        Self::FileSystem(path.into()).validated()
    }

    /// Creates validated opaque non-path Shell namespace bytes.
    ///
    /// # Errors
    ///
    /// Returns an error when the payload is empty or exceeds the descriptor byte limit.
    pub fn try_shell_namespace(
        bytes: impl Into<Vec<u8>>,
    ) -> Result<Self, LocationDescriptorValidationError> {
        Self::ShellNamespace(bytes.into()).validated()
    }

    /// Creates a validated Shell parsing-name descriptor.
    ///
    /// # Errors
    ///
    /// Returns an error when the name is empty or exceeds the descriptor byte limit.
    pub fn try_parsing_name(
        value: impl Into<String>,
    ) -> Result<Self, LocationDescriptorValidationError> {
        Self::ParsingName(value.into()).validated()
    }

    /// Creates a typed project-owned synthetic root descriptor.
    pub fn synthetic(root: SyntheticRoot) -> Self {
        Self::ParsingName(root.parsing_name().to_owned())
    }

    pub const FAVORITES_FOLDER_PREFIX: &'static str = "super-explorer:favorites/";
    pub const LUA_BOOKMARK_PREFIX: &'static str = "super-explorer:bookmark/";

    /// Creates a virtual Favorites listing for one bookmark folder.
    pub fn favorites_folder(id: Uuid) -> Self {
        Self::ParsingName(format!("{}{id}", Self::FAVORITES_FOLDER_PREFIX))
    }

    /// Returns the bookmark folder represented by a Favorites listing, if any.
    pub fn favorites_folder_id(&self) -> Option<Uuid> {
        match self {
            Self::ParsingName(value) => value
                .strip_prefix(Self::FAVORITES_FOLDER_PREFIX)
                .and_then(|rest| Uuid::parse_str(rest).ok()),
            Self::FileSystem(_)
            | Self::ShellNamespace(_)
            | Self::KnownFolder(_)
            | Self::Virtual(_) => None,
        }
    }

    /// Creates a non-container location that identifies one Lua bookmark.
    pub fn lua_bookmark(id: Uuid) -> Self {
        Self::ParsingName(format!("{}{id}", Self::LUA_BOOKMARK_PREFIX))
    }

    /// Returns the Lua bookmark represented by this descriptor, if any.
    pub fn lua_bookmark_id(&self) -> Option<Uuid> {
        match self {
            Self::ParsingName(value) => value
                .strip_prefix(Self::LUA_BOOKMARK_PREFIX)
                .and_then(|rest| Uuid::parse_str(rest).ok()),
            Self::FileSystem(_)
            | Self::ShellNamespace(_)
            | Self::KnownFolder(_)
            | Self::Virtual(_) => None,
        }
    }

    /// Creates a validated virtual-container location without exposing its filesystem path.
    ///
    /// # Errors
    ///
    /// Returns an error when the provider, generation, or component data does
    /// not satisfy the bounded virtual-location contract.
    pub fn try_virtual(
        provider_id: impl Into<String>,
        container_identity: [u8; 16],
        container_generation: u64,
        entry_id: Option<u64>,
        components: Vec<String>,
    ) -> Result<Self, LocationDescriptorValidationError> {
        Self::Virtual(VirtualLocationDescriptor {
            provider_id: provider_id.into(),
            public_authority: None,
            container_identity,
            container_generation,
            entry_id,
            provider_entry_key: None,
            components,
        })
        .validated()
    }

    /// Returns the immediate virtual parent, or `None` for a virtual root/non-virtual location.
    pub fn virtual_parent(&self) -> Option<Self> {
        let Self::Virtual(location) = self else {
            return None;
        };
        if location.components.is_empty() {
            return None;
        }
        let mut parent = location.clone();
        parent.components.pop();
        parent.entry_id = None;
        parent.provider_entry_key = None;
        Some(Self::Virtual(parent))
    }

    /// Returns the typed synthetic root represented by this descriptor.
    pub fn synthetic_root(&self) -> Option<SyntheticRoot> {
        match self {
            Self::ParsingName(value) => SyntheticRoot::from_parsing_name(value),
            Self::FileSystem(_)
            | Self::ShellNamespace(_)
            | Self::KnownFolder(_)
            | Self::Virtual(_) => None,
        }
    }

    /// Returns the provider payload size used by persistence and IPC bounds.
    pub fn encoded_payload_len(&self) -> usize {
        match self {
            Self::FileSystem(path) => path.as_os_str().len(),
            Self::ShellNamespace(bytes) => bytes.len(),
            Self::ParsingName(value) => value.len(),
            Self::KnownFolder(bytes) => bytes.len(),
            Self::Virtual(location) => {
                location.provider_id.len()
                    + location.public_authority.as_ref().map_or(0, String::len)
                    + location.container_identity.len()
                    + size_of::<u64>() * 2
                    + location.components.iter().map(String::len).sum::<usize>()
            }
        }
    }

    /// Validates non-empty and bounded external payload invariants.
    ///
    /// # Errors
    ///
    /// Returns an error when the descriptor is empty or exceeds the descriptor byte limit.
    pub fn validate(&self) -> Result<(), LocationDescriptorValidationError> {
        let empty = match self {
            Self::FileSystem(path) => path.as_os_str().is_empty(),
            Self::ShellNamespace(bytes) => bytes.is_empty(),
            Self::ParsingName(value) => value.is_empty(),
            Self::KnownFolder(_) => false,
            Self::Virtual(location) => {
                location.provider_id.is_empty()
                    || location.public_authority.as_ref().is_some_and(|authority| {
                        authority.is_empty()
                            || authority.len() > 255
                            || authority.contains(['/', '\\', '\0', '\r', '\n'])
                    })
                    || location.container_generation == 0
                    || location.container_identity == [0; 16]
                    || location.components.iter().any(|component| {
                        component.is_empty()
                            || matches!(component.as_str(), "." | "..")
                            || component.contains(['/', '\\', '\0'])
                    })
            }
        };
        if empty {
            return Err(match self {
                Self::Virtual(_) => LocationDescriptorValidationError::InvalidVirtual,
                _ => LocationDescriptorValidationError::Empty,
            });
        }
        let bytes = self.encoded_payload_len();
        if bytes > MAX_LOCATION_DESCRIPTOR_BYTES {
            return Err(LocationDescriptorValidationError::TooLarge {
                bytes,
                maximum: MAX_LOCATION_DESCRIPTOR_BYTES,
            });
        }
        Ok(())
    }

    fn validated(self) -> Result<Self, LocationDescriptorValidationError> {
        self.validate()?;
        Ok(self)
    }

    /// Borrows the filesystem path when this is a filesystem descriptor.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::FileSystem(path) => Some(path),
            Self::ShellNamespace(_)
            | Self::ParsingName(_)
            | Self::KnownFolder(_)
            | Self::Virtual(_) => None,
        }
    }
}

#[derive(Deserialize)]
enum LocationDescriptorWire {
    FileSystem(PathBuf),
    ShellNamespace(Vec<u8>),
    ParsingName(String),
    KnownFolder([u8; 16]),
    Virtual(VirtualLocationDescriptor),
}

impl<'de> Deserialize<'de> for LocationDescriptor {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: Deserializer<'de>,
    {
        let wire = LocationDescriptorWire::deserialize(deserializer)?;
        let descriptor = match wire {
            LocationDescriptorWire::FileSystem(path) => Self::FileSystem(path),
            LocationDescriptorWire::ShellNamespace(bytes) => Self::ShellNamespace(bytes),
            LocationDescriptorWire::ParsingName(value) => Self::ParsingName(value),
            LocationDescriptorWire::KnownFolder(bytes) => Self::KnownFolder(bytes),
            LocationDescriptorWire::Virtual(location) => Self::Virtual(location),
        };
        descriptor.validated().map_err(de::Error::custom)
    }
}

/// Failure to validate an external reconstructible location descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocationDescriptorValidationError {
    Empty,
    TooLarge { bytes: usize, maximum: usize },
    InvalidVirtual,
}

impl fmt::Display for LocationDescriptorValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("location descriptor payload must not be empty"),
            Self::TooLarge { bytes, maximum } => write!(
                formatter,
                "location descriptor payload is {bytes} bytes; maximum is {maximum}"
            ),
            Self::InvalidVirtual => formatter.write_str(
                "virtual location requires a provider, nonzero container identity/generation, and normalized components",
            ),
        }
    }
}

impl std::error::Error for LocationDescriptorValidationError {}

impl fmt::Debug for LocationDescriptor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileSystem(_) => {
                formatter.write_str("LocationDescriptor::FileSystem(<redacted>)")
            }
            Self::ShellNamespace(bytes) => formatter
                .debug_tuple("LocationDescriptor::ShellNamespace")
                .field(&format_args!("<{} opaque bytes>", bytes.len()))
                .finish(),
            Self::ParsingName(_) => {
                formatter.write_str("LocationDescriptor::ParsingName(<redacted>)")
            }
            Self::KnownFolder(_) => {
                formatter.write_str("LocationDescriptor::KnownFolder(<opaque-guid>)")
            }
            Self::Virtual(location) => formatter
                .debug_struct("LocationDescriptor::Virtual")
                .field("provider_id", &location.provider_id)
                .field("container_generation", &location.container_generation)
                .field("entry_id", &location.entry_id)
                .field("components", &location.components)
                .finish_non_exhaustive(),
        }
    }
}

impl fmt::Display for LocationDescriptor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileSystem(_) => formatter.write_str("<filesystem-location>"),
            Self::ShellNamespace(_) => formatter.write_str("<shell-namespace-location>"),
            Self::ParsingName(_) => formatter.write_str("<shell-parsing-name>"),
            Self::KnownFolder(_) => formatter.write_str("<known-folder>"),
            Self::Virtual(_) => formatter.write_str("<virtual-location>"),
        }
    }
}

/// Cooperative cancellation state shared by one request and its workers.
#[derive(Default)]
struct CancellationState {
    cancelled: AtomicBool,
    callbacks: Mutex<HashMap<Uuid, Arc<dyn Fn() + Send + Sync>>>,
}

#[derive(Clone, Default)]
pub struct CancellationToken(Arc<CancellationState>);

/// Aggregate outcome of one cooperative cancellation signal.
///
/// Callback panics are contained per callback so one faulty observer cannot
/// prevent later observers from receiving the cancellation notification.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CancellationSignalReport {
    pub callbacks_invoked: usize,
    pub panicked_callbacks: usize,
    pub already_cancelled: bool,
}

impl CancellationToken {
    /// Creates an active token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation. Repeated calls are idempotent.
    ///
    /// Each registered callback runs outside the token mutex and behind its own
    /// panic boundary. Call [`Self::cancel_with_report`] when aggregate callback
    /// diagnostics are required.
    pub fn cancel(&self) {
        let _ = self.cancel_with_report();
    }

    /// Requests cancellation and reports isolated callback failures.
    ///
    /// Repeated calls are idempotent. Each registered callback runs outside the
    /// token mutex and behind its own panic boundary.
    pub fn cancel_with_report(&self) -> CancellationSignalReport {
        let callbacks = {
            let mut callbacks = self
                .0
                .callbacks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.0.cancelled.swap(true, Ordering::AcqRel) {
                return CancellationSignalReport {
                    already_cancelled: true,
                    ..CancellationSignalReport::default()
                };
            }
            std::mem::take(&mut *callbacks)
        };
        let mut report = CancellationSignalReport::default();
        for callback in callbacks.into_values() {
            report.callbacks_invoked += 1;
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback()))
            {
                log_isolated_panic(
                    "model",
                    "cancellation_callback",
                    payload.as_ref(),
                    Some(file!()),
                );
                report.panicked_callbacks += 1;
            }
        }
        report
    }

    /// Returns whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    /// Registers a notification invoked once if cancellation occurs.
    ///
    /// If cancellation already happened, the callback is invoked synchronously and the returned
    /// registration is inert. Dropping an active registration removes its callback.
    pub fn register(
        &self,
        callback: impl Fn() + Send + Sync + 'static,
    ) -> CancellationRegistration {
        let callback: Arc<dyn Fn() + Send + Sync> = Arc::new(callback);
        let mut callbacks = self
            .0
            .callbacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.0.cancelled.load(Ordering::Acquire) {
            drop(callbacks);
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback()))
            {
                log_isolated_panic(
                    "model",
                    "cancellation_callback",
                    payload.as_ref(),
                    Some(file!()),
                );
            }
            return CancellationRegistration::inert();
        }
        let id = Uuid::new_v4();
        callbacks.insert(id, callback);
        CancellationRegistration {
            state: Arc::downgrade(&self.0),
            id: Some(id),
        }
    }
}

impl fmt::Debug for CancellationToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CancellationToken")
            .field("is_cancelled", &self.is_cancelled())
            .finish()
    }
}

/// Owned cancellation subscription; dropping it unregisters the callback.
pub struct CancellationRegistration {
    state: Weak<CancellationState>,
    id: Option<Uuid>,
}

impl CancellationRegistration {
    const fn inert() -> Self {
        Self {
            state: Weak::new(),
            id: None,
        }
    }
}

impl fmt::Debug for CancellationRegistration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CancellationRegistration")
            .field("active", &self.id.is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for CancellationRegistration {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else {
            return;
        };
        let Some(state) = self.state.upgrade() else {
            return;
        };
        state
            .callbacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
    }
}

/// Correlation and cancellation data attached to one asynchronous request.
#[derive(Clone, Debug)]
pub struct RequestContext {
    pub request_id: RequestId,
    pub tab_id: TabId,
    pub generation: Generation,
    pub cancellation: CancellationToken,
    pub deadline: RequestDeadline,
    /// Prefer the read-only archive browser for column navigation; not part of identity.
    pub archive_browsing: bool,
}

impl PartialEq for RequestContext {
    fn eq(&self, other: &Self) -> bool {
        self.request_id == other.request_id
            && self.tab_id == other.tab_id
            && self.generation == other.generation
    }
}

impl Eq for RequestContext {}

impl RequestContext {
    /// Allocates a request context for a tab generation.
    pub fn new(tab_id: TabId, generation: Generation) -> Self {
        Self {
            request_id: RequestId::new(),
            tab_id,
            generation,
            cancellation: CancellationToken::new(),
            deadline: RequestDeadline::none(),
            archive_browsing: false,
        }
    }

    /// Replaces the unbounded default with a monotonic request deadline.
    #[must_use]
    pub const fn with_deadline(mut self, deadline: RequestDeadline) -> Self {
        self.deadline = deadline;
        self
    }

    /// Rejects an event unless every correlation field still matches this active request.
    ///
    /// # Errors
    ///
    /// Returns the first cancelled or mismatched correlation dimension.
    pub fn validate_event(&self, event: &Self) -> Result<(), RequestRejection> {
        if self.cancellation.is_cancelled() {
            return Err(RequestRejection::Cancelled);
        }
        if self.deadline.is_elapsed_at(std::time::Instant::now()) {
            return Err(RequestRejection::DeadlineElapsed);
        }
        if self.request_id != event.request_id {
            return Err(RequestRejection::RequestId);
        }
        if self.tab_id != event.tab_id {
            return Err(RequestRejection::TabId);
        }
        if self.generation != event.generation {
            return Err(RequestRejection::Generation);
        }
        Ok(())
    }
}

/// Reason an asynchronous event cannot mutate current tab state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestRejection {
    Cancelled,
    DeadlineElapsed,
    RequestId,
    TabId,
    Generation,
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        path::{Path, PathBuf},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use super::*;

    #[test]
    fn virtual_location_is_canonical_persistent_and_generation_bound() {
        let root = LocationDescriptor::try_virtual("rust-7z", [7; 16], 3, None, vec![]).unwrap();
        let nested = LocationDescriptor::try_virtual(
            "rust-7z",
            [7; 16],
            3,
            Some(42),
            vec!["docs".into(), "api".into()],
        )
        .unwrap();
        assert_eq!(
            nested.virtual_parent().unwrap().virtual_parent(),
            Some(root)
        );
        let json = serde_json::to_string(&nested).unwrap();
        assert_eq!(
            serde_json::from_str::<LocationDescriptor>(&json).unwrap(),
            nested
        );
        assert!(LocationDescriptor::try_virtual("", [7; 16], 3, None, vec![]).is_err());
        assert!(LocationDescriptor::try_virtual("rust-7z", [0; 16], 3, None, vec![]).is_err());
        assert!(LocationDescriptor::try_virtual("rust-7z", [7; 16], 0, None, vec![]).is_err());
        assert!(
            LocationDescriptor::try_virtual("rust-7z", [7; 16], 3, None, vec!["..".into()])
                .is_err()
        );
    }

    #[test]
    fn network_unc_parts_split_host_share_and_reject_device_paths() {
        assert_eq!(
            network_unc_parts(Path::new(r"\\122.116.110.30\Multimedia")),
            Some(vec!["122.116.110.30".into(), "Multimedia".into()])
        );
        assert_eq!(
            network_unc_parts(Path::new(r"\\server\")),
            Some(vec!["server".into()])
        );
        assert_eq!(
            network_unc_parts(Path::new(r"\\?\UNC\server\share\folder")),
            Some(vec!["server".into(), "share".into(), "folder".into()])
        );
        assert_eq!(network_unc_parts(Path::new(r"D:\Users")), None);
        assert_eq!(network_unc_parts(Path::new(r"\\.\pipe\foo")), None);
        assert_eq!(network_unc_parts(Path::new(r"\\?\d:\")), None);
        assert_eq!(network_unc_parts(Path::new(r"\\")), None);
    }

    #[test]
    fn wsl_unc_and_linux_namespace_are_not_local_ntfs() {
        let distro = LocationDescriptor::file_system(r"\\wsl.localhost\Ubuntu-24.04\");
        let nested = LocationDescriptor::file_system(r"\\wsl$\Ubuntu-24.04\home");
        let linux = LocationDescriptor::ParsingName(LINUX_NAMESPACE.to_owned());
        let local = LocationDescriptor::file_system(r"C:\Users");
        assert_eq!(distro.file_system_kind(), Some(FileSystemKind::Wsl));
        assert_eq!(nested.file_system_kind(), Some(FileSystemKind::Wsl));
        assert_eq!(linux.file_system_kind(), Some(FileSystemKind::Wsl));
        assert_eq!(local.file_system_kind(), Some(FileSystemKind::Local));
        assert!(is_wsl_distribution_root_path(Path::new(
            r"\\wsl.localhost\Ubuntu-24.04\"
        )));
        assert!(!is_wsl_distribution_root_path(Path::new(
            r"\\wsl.localhost\Ubuntu-24.04\home"
        )));
        assert_eq!(
            wsl_unc_distribution_name(Path::new(r"\\wsl$\Ubuntu-24.04\etc")).as_deref(),
            Some("Ubuntu-24.04")
        );
    }

    #[test]
    fn typed_ids_preserve_equality_hash_and_serialization_contracts() {
        let tab = TabId::new();
        let tab_json = serde_json::to_string(&tab).expect("serialize tab id");
        assert_eq!(
            serde_json::from_str::<TabId>(&tab_json).expect("deserialize tab id"),
            tab
        );
        assert_eq!(HashSet::from([tab]).len(), 1);

        let request = RequestId::new();
        let request_json = serde_json::to_string(&request).expect("serialize request id");
        assert_eq!(
            serde_json::from_str::<RequestId>(&request_json).expect("deserialize request id"),
            request
        );
        assert_eq!(HashSet::from([request]).len(), 1);

        let item = ShellItemId::from_provider_bytes([1, 2, 3]).expect("non-empty identity");
        let item_json = serde_json::to_string(&item).expect("serialize shell item id");
        assert_eq!(
            serde_json::from_str::<ShellItemId>(&item_json).expect("deserialize shell item id"),
            item
        );
        assert_eq!(HashSet::from([item]).len(), 1);
        assert!(ShellItemId::from_provider_bytes([]).is_none());

        let generation = Generation::new(7);
        let generation_json = serde_json::to_string(&generation).expect("serialize generation");
        assert_eq!(
            serde_json::from_str::<Generation>(&generation_json).expect("deserialize generation"),
            generation
        );
        assert_eq!(HashSet::from([generation]).len(), 1);
        assert_eq!(generation.checked_next(), Some(Generation::new(8)));
        assert_eq!(Generation::new(u64::MAX).checked_next(), None);
    }

    #[test]
    fn location_logs_redact_sensitive_path_but_serialization_round_trips() {
        let sensitive = r"C:\Users\Secret Person\private\file.txt";
        let location = LocationDescriptor::file_system(sensitive);
        assert!(!format!("{location}").contains("Secret Person"));
        assert!(!format!("{location:?}").contains("Secret Person"));

        let json = serde_json::to_string(&location).expect("serialize descriptor");
        let decoded: LocationDescriptor =
            serde_json::from_str(&json).expect("deserialize descriptor");
        assert_eq!(decoded, location);
        assert_eq!(decoded.path(), Some(PathBuf::from(sensitive).as_path()));
    }

    #[test]
    fn location_boundaries_validate_synthetic_empty_oversized_and_unknown_data() {
        for root in [
            SyntheticRoot::Home,
            SyntheticRoot::QuickAccess,
            SyntheticRoot::Favorites,
        ] {
            let descriptor = LocationDescriptor::synthetic(root);
            assert_eq!(descriptor.synthetic_root(), Some(root));
            let json = serde_json::to_string(&descriptor).expect("serialize synthetic root");
            let decoded: LocationDescriptor =
                serde_json::from_str(&json).expect("deserialize synthetic root");
            assert_eq!(decoded, descriptor);
        }

        assert_eq!(
            LocationDescriptor::try_shell_namespace([]),
            Err(LocationDescriptorValidationError::Empty)
        );
        assert!(matches!(
            LocationDescriptor::try_parsing_name("x".repeat(MAX_LOCATION_DESCRIPTOR_BYTES + 1)),
            Err(LocationDescriptorValidationError::TooLarge { .. })
        ));
        assert!(serde_json::from_str::<LocationDescriptor>(r#"{"FutureRoot":"opaque"}"#).is_err());
        let oversized = serde_json::to_string(&serde_json::json!({
            "ShellNamespace": vec![1_u8; MAX_LOCATION_DESCRIPTOR_BYTES + 1]
        }))
        .expect("serialize oversized wire value");
        assert!(serde_json::from_str::<LocationDescriptor>(&oversized).is_err());
    }

    #[test]
    fn favorites_and_lua_bookmark_parsing_names_round_trip() {
        let root = LocationDescriptor::synthetic(SyntheticRoot::Favorites);
        assert_eq!(root.synthetic_root(), Some(SyntheticRoot::Favorites));
        assert_eq!(root.editable_text(), "super-explorer:favorites");
        assert_eq!(root.favorites_folder_id(), None);
        assert_eq!(root.lua_bookmark_id(), None);

        let folder_id = Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap();
        let folder = LocationDescriptor::favorites_folder(folder_id);
        assert_eq!(folder.synthetic_root(), None);
        assert_eq!(folder.favorites_folder_id(), Some(folder_id));
        assert_eq!(
            folder.editable_text(),
            "super-explorer:favorites/11111111-1111-1111-1111-111111111111"
        );
        assert_eq!(folder.lua_bookmark_id(), None);

        let bookmark_id = Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap();
        let lua = LocationDescriptor::lua_bookmark(bookmark_id);
        assert_eq!(lua.lua_bookmark_id(), Some(bookmark_id));
        assert_eq!(lua.favorites_folder_id(), None);
        assert_eq!(lua.synthetic_root(), None);
    }

    #[test]
    fn request_validation_rejects_each_stale_dimension_and_cancellation() {
        let active = RequestContext::new(TabId::new(), Generation::new(4));
        assert_eq!(active.validate_event(&active.clone()), Ok(()));

        let mut event = active.clone();
        event.request_id = RequestId::new();
        assert_eq!(
            active.validate_event(&event),
            Err(RequestRejection::RequestId)
        );

        let mut event = active.clone();
        event.tab_id = TabId::new();
        assert_eq!(active.validate_event(&event), Err(RequestRejection::TabId));

        let mut event = active.clone();
        event.generation = Generation::new(5);
        assert_eq!(
            active.validate_event(&event),
            Err(RequestRejection::Generation)
        );

        active.cancellation.cancel();
        assert_eq!(
            active.validate_event(&active.clone()),
            Err(RequestRejection::Cancelled)
        );
    }

    #[test]
    fn request_validation_rejects_elapsed_deadline() {
        let now = std::time::Instant::now();
        let active = RequestContext::new(TabId::new(), Generation::default()).with_deadline(
            RequestDeadline::after(now, std::time::Duration::from_nanos(1))
                .expect("small deadline"),
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
        assert_eq!(
            active.validate_event(&active.clone()),
            Err(RequestRejection::DeadlineElapsed)
        );
    }

    #[test]
    fn cancellation_handles_before_during_repeat_and_dropped_consumer() {
        let cancelled_before = CancellationToken::new();
        cancelled_before.cancel();
        let immediate_calls = Arc::new(AtomicUsize::new(0));
        let calls = Arc::clone(&immediate_calls);
        let registration = cancelled_before.register(move || {
            calls.fetch_add(1, Ordering::Relaxed);
        });
        assert!(cancelled_before.is_cancelled());
        assert_eq!(immediate_calls.load(Ordering::Relaxed), 1);
        drop(registration);

        let during_work = CancellationToken::new();
        let callback_calls = Arc::new(AtomicUsize::new(0));
        let calls = Arc::clone(&callback_calls);
        let _registration = during_work.register(move || {
            calls.fetch_add(1, Ordering::Relaxed);
        });
        during_work.cancel();
        during_work.cancel();
        assert_eq!(callback_calls.load(Ordering::Relaxed), 1);

        let dropped_consumer = CancellationToken::new();
        let dropped_calls = Arc::new(AtomicUsize::new(0));
        let calls = Arc::clone(&dropped_calls);
        let registration = dropped_consumer.register(move || {
            calls.fetch_add(1, Ordering::Relaxed);
        });
        drop(registration);
        dropped_consumer.cancel();
        assert_eq!(dropped_calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn cancellation_isolates_each_callback_panic_and_reports_it() {
        let token = CancellationToken::new();
        let ran_after_panic = Arc::new(AtomicUsize::new(0));
        let _first = token.register(|| panic!("faulty cancellation callback"));
        let ran = Arc::clone(&ran_after_panic);
        let _second = token.register(move || {
            ran.fetch_add(1, Ordering::Relaxed);
        });
        let report = token.cancel_with_report();
        assert_eq!(report.callbacks_invoked, 2);
        assert_eq!(report.panicked_callbacks, 1);
        assert!(!report.already_cancelled);
        assert_eq!(ran_after_panic.load(Ordering::Relaxed), 1);
        assert_eq!(
            token.cancel_with_report(),
            CancellationSignalReport {
                already_cancelled: true,
                ..CancellationSignalReport::default()
            }
        );
    }
}
