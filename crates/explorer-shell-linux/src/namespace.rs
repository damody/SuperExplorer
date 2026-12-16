//! Breadcrumb ancestry and child-folder menus for the address bar.
//!
//! TODO(L3): Linux namespace roots (此電腦 = mount list, XDG user dirs, GTK bookmarks, Trash).

use std::{
    fs,
    hash::{Hash as _, Hasher as _},
    path::{Path, PathBuf},
};

use explorer_common::ExplorerError;
use explorer_model::{
    BreadcrumbIconHint, BreadcrumbMenuItem, BreadcrumbSegment, BreadcrumbSegmentId,
    BreadcrumbTerminal, ExplorerEvent, LocationDescriptor, RequestContext,
};

use crate::{
    errors::{cancelled, io_error, unsupported},
    service::ServiceContext,
};

fn segment(path: PathBuf, display_name: String, icon_hint: BreadcrumbIconHint) -> BreadcrumbSegment {
    let location = LocationDescriptor::file_system(path);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    location.hash(&mut hasher);
    BreadcrumbSegment {
        id: BreadcrumbSegmentId(hasher.finish()),
        display_name,
        location,
        icon_hint,
        is_container: true,
    }
}

/// `/` first (shown as a drive), then one folder segment per component.
pub(crate) fn path_breadcrumbs(path: &Path) -> Vec<BreadcrumbSegment> {
    let mut segments = vec![segment(
        PathBuf::from("/"),
        "/".to_owned(),
        BreadcrumbIconHint::Drive,
    )];
    let mut current = PathBuf::from("/");
    for component in path.components() {
        if let std::path::Component::Normal(name) = component {
            current.push(name);
            segments.push(segment(
                current.clone(),
                name.to_string_lossy().into_owned(),
                BreadcrumbIconHint::Folder,
            ));
        }
    }
    segments
}

pub(crate) fn resolve_ancestry(
    service: &ServiceContext,
    context: &RequestContext,
    location: &LocationDescriptor,
) -> Result<(), ExplorerError> {
    if location.synthetic_root().is_some() {
        // Home / Quick access / Favorites are rendered by the UI itself.
        service.publish(ExplorerEvent::AncestryFinished {
            context: context.clone(),
            outcome: BreadcrumbTerminal::Empty,
        });
        return Ok(());
    }
    let Some(path) = location.path().filter(|path| path.has_root()) else {
        return Err(unsupported("resolve ancestry", "L3 (non-filesystem namespaces)"));
    };
    service.publish(ExplorerEvent::AncestryBatch {
        context: context.clone(),
        segments: path_breadcrumbs(path),
    });
    service.publish(ExplorerEvent::AncestryFinished {
        context: context.clone(),
        outcome: BreadcrumbTerminal::Finished,
    });
    Ok(())
}

/// Lists visible sub-folders (dotfolders hidden, like Explorer hides hidden items) by name.
pub(crate) fn enumerate_child_containers(
    service: &ServiceContext,
    context: &RequestContext,
    parent: &LocationDescriptor,
    segment_id: BreadcrumbSegmentId,
    menu_generation: u64,
) -> Result<(), ExplorerError> {
    const OPERATION: &str = "enumerate child containers";
    let Some(path) = parent.path() else {
        return Err(unsupported(OPERATION, "L3 (non-filesystem namespaces)"));
    };
    let reader = fs::read_dir(path).map_err(|error| io_error(OPERATION, path, &error))?;
    let mut children = Vec::new();
    for item in reader.flatten() {
        if context.cancellation.is_cancelled() {
            return Err(cancelled(OPERATION));
        }
        let name = item.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let child = item.path();
        if fs::metadata(&child).is_ok_and(|metadata| metadata.is_dir()) {
            children.push(BreadcrumbMenuItem {
                display_name: name,
                location: LocationDescriptor::file_system(child),
            });
        }
    }
    children.sort_by_cached_key(|item| item.display_name.to_lowercase());
    let outcome = if children.is_empty() {
        BreadcrumbTerminal::Empty
    } else {
        service.publish(ExplorerEvent::ChildContainersBatch {
            context: context.clone(),
            segment_id,
            menu_generation,
            children,
        });
        BreadcrumbTerminal::Finished
    };
    service.publish(ExplorerEvent::ChildContainersFinished {
        context: context.clone(),
        segment_id,
        menu_generation,
        outcome,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breadcrumbs_start_at_root() {
        let segments = path_breadcrumbs(Path::new("/home/user/docs"));
        let names = segments
            .iter()
            .map(|segment| segment.display_name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["/", "home", "user", "docs"]);
        assert_eq!(
            segments[2].location,
            LocationDescriptor::file_system("/home/user")
        );
        assert_eq!(segments[0].icon_hint, BreadcrumbIconHint::Drive);
        assert_eq!(path_breadcrumbs(Path::new("/")).len(), 1);
    }
}
