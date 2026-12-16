#![cfg(target_os = "linux")]
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented
    )
)]
//! Linux / freedesktop adapter implementing the `ExplorerService` protocol.
//!
//! The crate mirrors `explorer-shell-win`'s command/event contract. Each
//! subsystem lives in its own module and owns exactly the command handlers in
//! [`dispatch`]; later porting phases (L1–L4) replace the "unsupported" stubs in
//! their modules without touching the others:
//!
//! | module | commands | phase |
//! |---|---|---|
//! | `fs_enum` | Navigate, Refresh, OpenItem(tab), EnumerateColumn, ResolveColumnCycle | L0 |
//! | `watch` | directory change notifications (`DirectoryChanged`) | L0 |
//! | `namespace` | ResolveAncestry, EnumerateChildContainers | L0 (roots: L3) |
//! | `open_with` | OpenItem(DefaultApplication) | L0 (Open With: L2) |
//! | `file_ops`, `trash` | ExecuteFileOperation | L1 |
//! | `clipboard` | DataTransfer | L1 |
//! | `icons` | LoadShellIcon | L2 |
//! | `thumbnails` | LoadThumbnail, ClearThumbnailCache | L2 |
//! | `preview` | PreviewHost | L2 |
//! | `context_menu` | ShowContextMenu | L2 |
//! | `search` | StartSearch | L3 |
//! | `lock_owners` | DiscoverLockOwners, CloseLockOwners | L3 |
//! | `mounts`, `properties` | (no command yet) | L3 |

mod clipboard;
mod context_menu;
mod dispatch;
mod errors;
mod file_ops;
mod fs_enum;
mod icons;
mod lock_owners;
mod media_workers;
mod mounts;
mod namespace;
mod open_with;
mod preview;
mod properties;
mod search;
mod service;
mod thumbnails;
mod trash;
mod watch;

pub use errors::UNSUPPORTED_ON_LINUX_OPERATION_PREFIX;
pub use explorer_linux_fileops::transfer::DesktopTransfer;
pub use fs_enum::{filesystem_item_id, local_file_entry};
pub use open_with::{
    OpenWithApp, open_default, open_default_detached, open_terminal, open_with,
    open_with_candidates, set_default_app,
};
pub use service::LinuxShellService;
pub use thumbnails::load_thumbnail_blocking;
pub use trash::{empty_trash, is_trashed_item, restore_from_trash};
