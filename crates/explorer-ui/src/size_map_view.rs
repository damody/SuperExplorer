//! Narrow host/UI boundary for the one Size Map example.
//!
//! The application owns filesystem measurement and adapts the public plugin
//! ABI. GPUI receives only copied node state and a data-only rectangle plan.

use std::{collections::HashMap, path::PathBuf, sync::Arc};

use explorer_extension_ui_api::{
    NavigationRequestV1, StableIdV1, ViewNavigationOperationV1, ViewSelectionOperationV1,
    ViewSelectionRequestV1, ViewSnapshotIdentityV1,
};
use explorer_model::{RequestContext, ShellItemId};

/// Stable identity of the first extension-provided view.
pub const FOLDER_SIZE_MAP_VIEW_ID: &str = "rust-folder-size-map-view:folder-size-map";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SizeMapViewConfigV1 {
    pub view_id: String,
    pub display_name: String,
}

impl Default for SizeMapViewConfigV1 {
    fn default() -> Self {
        Self {
            view_id: FOLDER_SIZE_MAP_VIEW_ID.to_owned(),
            display_name: "Size Map".to_owned(),
        }
    }
}

/// App-owned request for one direct child folder. Files retain their Shell
/// metadata size; directory totals are measured outside GPUI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SizeMapMeasureRequestV1 {
    pub context: RequestContext,
    pub item_id: ShellItemId,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SizeMapMeasureResultV1 {
    pub context: RequestContext,
    pub item_id: ShellItemId,
    pub exact_bytes: Option<u64>,
    pub partial: bool,
    pub error: Option<String>,
    /// Bounded owned recursive nodes discovered below this direct child.
    pub tree_nodes: Vec<SizeMapTreeNodeV1>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SizeMapTreeNodeV1 {
    pub item_id: ShellItemId,
    pub root_item_id: ShellItemId,
    pub parent_item_id: ShellItemId,
    pub location: explorer_model::LocationDescriptor,
    pub display_name: String,
    pub type_name: String,
    pub is_container: bool,
    pub exact_bytes: Option<u64>,
    pub partial: bool,
    pub error: Option<String>,
}

/// Public-data-shaped node snapshot passed through the app adapter to the
/// renderer. It deliberately contains no path, Shell interface or GPUI type.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SizeMapNodeV1 {
    pub item_id: ShellItemId,
    pub selection_item_id: ShellItemId,
    pub parent_item_id: Option<ShellItemId>,
    pub location: explorer_model::LocationDescriptor,
    pub display_name: String,
    pub type_name: String,
    pub is_container: bool,
    pub exact_bytes: Option<u64>,
    pub partial: bool,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SizeMapViewportV1 {
    pub width: f32,
    pub height: f32,
    pub dpi_milli: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SizeMapRenderContextV1 {
    pub request_context: RequestContext,
    pub nodes: Vec<SizeMapNodeV1>,
    pub selected: Vec<ShellItemId>,
    pub viewport_width_milli: u32,
    pub viewport_height_milli: u32,
    pub dark_theme: bool,
}

/// Coordinates are logical pixels within the supplied viewport. GPUI owns
/// painting and hit testing; the plugin owns only this immutable layout data.
#[derive(Clone, Debug, PartialEq)]
pub struct SizeMapRectangleV1 {
    /// Opaque public node identity used only by the host interaction bridge.
    pub node_id: Option<StableIdV1>,
    /// `None` is a host-owned aggregate such as `Other`; it is accessible but
    /// deliberately has no selection/open authority.
    pub item_id: Option<ShellItemId>,
    pub interaction_target: Option<SizeMapInteractionTargetV1>,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub label: String,
    pub detail: String,
    pub color: crate::theme::Rgba8,
    pub status: String,
    /// Real items represented by a synthetic aggregate rectangle. They remain
    /// searchable and keyboard/UIA reachable without receiving a visible
    /// rectangle or granting the aggregate itself navigation authority.
    pub aggregate_items: Vec<SizeMapAggregateItemV1>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SizeMapInteractionTargetV1 {
    pub item_id: ShellItemId,
    pub selection_item_id: ShellItemId,
    pub location: explorer_model::LocationDescriptor,
    pub is_container: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SizeMapAggregateItemV1 {
    pub item_id: ShellItemId,
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SizeMapRenderPlanV1 {
    pub snapshot: Option<ViewSnapshotIdentityV1>,
    pub rectangles: Vec<SizeMapRectangleV1>,
    pub status: Option<String>,
    /// False means the host must render the normal Details fallback instead
    /// of covering it with an empty extension surface.
    pub available: bool,
}

/// Host-owned bridge from public opaque node requests to current row indexes.
/// It contains no callback and is never sent across the plugin ABI.
#[derive(Clone, Debug)]
pub struct ViewSelectionBridgeV1 {
    snapshot: ViewSnapshotIdentityV1,
    rows: HashMap<StableIdV1, usize>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AuthorizedViewNavigationV1 {
    pub row_index: usize,
    pub new_tab: bool,
    pub reveal_only: bool,
}

impl ViewSelectionBridgeV1 {
    #[must_use]
    pub fn new(snapshot: ViewSnapshotIdentityV1, rows: HashMap<StableIdV1, usize>) -> Self {
        Self { snapshot, rows }
    }

    #[must_use]
    pub const fn snapshot(&self) -> ViewSnapshotIdentityV1 {
        self.snapshot
    }

    #[must_use]
    pub fn authorize_selection(&self, request: &ViewSelectionRequestV1) -> Option<usize> {
        if request.snapshot != self.snapshot
            || !self.snapshot.is_valid()
            || request.operation != ViewSelectionOperationV1::REPLACE
            || request.node_ids.len() != 1
        {
            return None;
        }
        self.rows.get(&request.node_ids[0]).copied()
    }

    #[must_use]
    pub fn authorize_navigation(
        &self,
        request: &NavigationRequestV1,
    ) -> Option<AuthorizedViewNavigationV1> {
        if !request.is_well_formed() || request.snapshot != self.snapshot {
            return None;
        }
        Some(AuthorizedViewNavigationV1 {
            row_index: *self.rows.get(&request.node_id)?,
            new_tab: request.operation == ViewNavigationOperationV1::OPEN_NEW_TAB,
            reveal_only: request.operation == ViewNavigationOperationV1::REVEAL,
        })
    }
}

/// Application-owned bridge for this single extension view. The application
/// schedules measurement, filters stale generations, and invokes the public
/// ABI renderer; the UI only presents owned snapshots and routes actions.
pub trait ExtensionSizeMapRuntimePortV1: Send + Sync {
    fn config(&self) -> SizeMapViewConfigV1;
    fn submit_measure_requests(&self, requests: Vec<SizeMapMeasureRequestV1>);
    fn cancel_measure_context(&self, context: &RequestContext);
    fn drain_measure_results(&self) -> Vec<SizeMapMeasureResultV1>;
    /// Moves completed asynchronous render plans into the host cache. Returns
    /// true only when GPUI needs another frame to consume a newly-ready plan.
    fn drain_render_results(&self) -> bool {
        false
    }
    fn render_size_map(&self, context: SizeMapRenderContextV1) -> SizeMapRenderPlanV1;
}

pub type SizeMapRuntimeHandleV1 = Arc<dyn ExtensionSizeMapRuntimePortV1>;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SizeMapVisualsV1 {
    pub values: HashMap<ShellItemId, SizeMapMeasuredValueV1>,
    pub tree_nodes: HashMap<ShellItemId, SizeMapTreeNodeV1>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SizeMapMeasuredValueV1 {
    pub exact_bytes: Option<u64>,
    pub partial: bool,
    pub error: Option<String>,
}

impl SizeMapVisualsV1 {
    // Batch totals can arrive long before the hierarchy, or succeed when
    // the tree exceeds its node limit. Merge only into the render snapshot.
    pub(crate) fn apply_folder_totals(
        &mut self,
        context: &RequestContext,
        sizes: &crate::folder_size_column::FolderSizeColumnVisuals,
    ) {
        if !sizes.context.as_ref().is_some_and(|current| {
            current.tab_id == context.tab_id && current.generation == context.generation
        }) {
            return;
        }
        for id in sizes.values.keys() {
            if let Some(bytes) = sizes.value_for(id) {
                let value = self.values.entry(id.clone()).or_default();
                if value.partial || value.exact_bytes.is_none() {
                    *value = SizeMapMeasuredValueV1 {
                        exact_bytes: Some(bytes),
                        ..Default::default()
                    };
                }
            }
        }
    }

    pub fn node_for(&self, entry: &explorer_model::FileEntry) -> SizeMapNodeV1 {
        let measured = self.values.get(&entry.id);
        let exact_bytes = if entry.is_container {
            measured.and_then(|value| (!value.partial).then_some(value.exact_bytes).flatten())
        } else {
            entry.metadata.size_bytes.or_else(|| {
                measured
                    .filter(|value| !value.partial)
                    .and_then(|value| value.exact_bytes)
            })
        };
        SizeMapNodeV1 {
            item_id: entry.id.clone(),
            selection_item_id: entry.id.clone(),
            parent_item_id: None,
            location: entry.location.clone(),
            display_name: entry.display_name.clone(),
            type_name: entry
                .metadata
                .type_display
                .clone()
                .unwrap_or_else(|| if entry.is_container { "Folder" } else { "File" }.to_owned()),
            is_container: entry.is_container,
            exact_bytes,
            partial: measured.is_some_and(|value| value.partial),
            error: measured.and_then(|value| value.error.clone()),
        }
    }

    pub fn recursive_nodes_for(&self, entries: &[explorer_model::FileEntry]) -> Vec<SizeMapNodeV1> {
        thread_local! {
            static RECURSIVE_NODES_CACHE: std::cell::RefCell<Option<((usize, usize, u64), Vec<SizeMapNodeV1>)>> =
                const { std::cell::RefCell::new(None) };
        }
        let cache_key = (
            entries.len(),
            self.tree_nodes.len(),
            self.recursive_nodes_fingerprint(entries),
        );
        if let Some(cached) = RECURSIVE_NODES_CACHE.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|(key, nodes)| (*key == cache_key).then(|| nodes.clone()))
        }) {
            return cached;
        }
        let mut nodes = entries
            .iter()
            .map(|entry| self.node_for(entry))
            .collect::<Vec<_>>();
        nodes.sort_by(|left, right| left.display_name.cmp(&right.display_name));
        let mut emitted = nodes
            .iter()
            .map(|node| node.item_id.clone())
            .collect::<std::collections::HashSet<_>>();
        let mut remaining = self.tree_nodes.values().collect::<Vec<_>>();
        remaining.sort_by(|left, right| {
            left.display_name.cmp(&right.display_name).then_with(|| {
                left.item_id
                    .provider_bytes()
                    .cmp(right.item_id.provider_bytes())
            })
        });
        while !remaining.is_empty() {
            let before = remaining.len();
            let mut deferred = Vec::new();
            for node in remaining {
                if !emitted.contains(&node.parent_item_id) {
                    deferred.push(node);
                    continue;
                }
                emitted.insert(node.item_id.clone());
                nodes.push(SizeMapNodeV1 {
                    item_id: node.item_id.clone(),
                    selection_item_id: node.root_item_id.clone(),
                    parent_item_id: Some(node.parent_item_id.clone()),
                    location: node.location.clone(),
                    display_name: node.display_name.clone(),
                    type_name: node.type_name.clone(),
                    is_container: node.is_container,
                    exact_bytes: node.exact_bytes,
                    partial: node.partial,
                    error: node.error.clone(),
                });
            }
            if deferred.len() == before {
                break;
            }
            remaining = deferred;
        }
        RECURSIVE_NODES_CACHE.with(|slot| {
            *slot.borrow_mut() = Some((cache_key, nodes.clone()));
        });
        nodes
    }

    fn recursive_nodes_fingerprint(&self, entries: &[explorer_model::FileEntry]) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut state = std::collections::hash_map::DefaultHasher::new();
        for entry in entries {
            entry.id.hash(&mut state);
            entry.display_name.hash(&mut state);
            entry.location.hash(&mut state);
            entry.is_container.hash(&mut state);
            entry.metadata.size_bytes.hash(&mut state);
            entry.metadata.type_display.hash(&mut state);
            if let Some(measured) = self.values.get(&entry.id) {
                true.hash(&mut state);
                measured.exact_bytes.hash(&mut state);
                measured.partial.hash(&mut state);
                measured.error.hash(&mut state);
            } else {
                false.hash(&mut state);
            }
        }
        let mut tree_xor = 0_u64;
        let mut tree_sum = 0_u64;
        for (id, node) in &self.tree_nodes {
            let mut item_hasher = std::collections::hash_map::DefaultHasher::new();
            id.hash(&mut item_hasher);
            node.item_id.hash(&mut item_hasher);
            node.root_item_id.hash(&mut item_hasher);
            node.parent_item_id.hash(&mut item_hasher);
            node.location.hash(&mut item_hasher);
            node.display_name.hash(&mut item_hasher);
            node.type_name.hash(&mut item_hasher);
            node.is_container.hash(&mut item_hasher);
            node.exact_bytes.hash(&mut item_hasher);
            node.partial.hash(&mut item_hasher);
            node.error.hash(&mut item_hasher);
            let h = item_hasher.finish();
            tree_xor ^= h;
            tree_sum = tree_sum.wrapping_add(h);
        }
        tree_xor.hash(&mut state);
        tree_sum.hash(&mut state);
        state.finish()
    }
}

pub fn is_supported_size_map_config(config: &SizeMapViewConfigV1) -> bool {
    config.view_id == FOLDER_SIZE_MAP_VIEW_ID && !config.display_name.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use explorer_extension_ui_api::{EXTENSION_ID_NAMESPACE_V1, ViewNavigationOperationV1};

    #[test]
    fn size_map_uses_current_complete_totals_while_tree_is_pending() {
        use crate::folder_size_column::{
            FolderSizeColumnVisuals, FolderSizeResultV1, VisualColumnConfigV1,
        };
        use explorer_model::{FileEntry, Generation, LocationDescriptor, TabId};

        let tab = TabId::new();
        let context = RequestContext::new(tab, Generation::new(1));
        let mut sizes = FolderSizeColumnVisuals::new(VisualColumnConfigV1::default());
        sizes.begin_context(&context);
        let mut map = SizeMapVisualsV1::default();
        let mut entries = Vec::new();
        for (index, bytes) in [9_000_000_000, 3_000_000_000, 0].into_iter().enumerate() {
            let id = ShellItemId::from_provider_bytes(index.to_le_bytes()).unwrap();
            sizes.insert_result(FolderSizeResultV1 {
                context: context.clone(),
                item_id: id.clone(),
                exact_bytes: Some(bytes),
                directory_facts: None,
                partial: false,
                error: None,
            });
            map.values.insert(
                id.clone(),
                SizeMapMeasuredValueV1 {
                    exact_bytes: None,
                    partial: true,
                    error: Some("Shared folder snapshot".into()),
                },
            );
            entries.push(FileEntry {
                id,
                display_name: index.to_string(),
                location: LocationDescriptor::file_system(index.to_string()),
                is_container: true,
                metadata: Default::default(),
            });
        }
        map.apply_folder_totals(&RequestContext::new(tab, Generation::new(2)), &sizes);
        assert!(
            map.recursive_nodes_for(&entries)
                .iter()
                .all(|n| n.exact_bytes.is_none())
        );
        map.apply_folder_totals(&RequestContext::new(tab, Generation::new(1)), &sizes);
        let nodes = map.recursive_nodes_for(&entries);
        assert_eq!(
            nodes.iter().map(|n| n.exact_bytes).collect::<Vec<_>>(),
            [Some(9_000_000_000), Some(3_000_000_000), Some(0)]
        );
        assert!(nodes.iter().all(|n| !n.partial && n.error.is_none()));
    }

    #[test]
    fn interaction_bridge_authorizes_current_opaque_nodes_only() {
        let snapshot = ViewSnapshotIdentityV1 {
            location_generation: 2,
            refresh_generation: 3,
            render_revision: 5,
        };
        let node_id = StableIdV1::new(EXTENSION_ID_NAMESPACE_V1, 8);
        let bridge = ViewSelectionBridgeV1::new(snapshot, HashMap::from([(node_id, 7)]));
        let selection = ViewSelectionRequestV1 {
            snapshot,
            operation: ViewSelectionOperationV1::REPLACE,
            node_ids: vec![node_id].into(),
        };
        assert_eq!(bridge.authorize_selection(&selection), Some(7));
        let navigation = NavigationRequestV1 {
            snapshot,
            operation: ViewNavigationOperationV1::OPEN_NEW_TAB,
            node_id,
        };
        assert_eq!(
            bridge.authorize_navigation(&navigation),
            Some(AuthorizedViewNavigationV1 {
                row_index: 7,
                new_tab: true,
                reveal_only: false,
            })
        );
        let stale = ViewSnapshotIdentityV1 {
            refresh_generation: 4,
            ..snapshot
        };
        assert_eq!(
            bridge.authorize_navigation(&NavigationRequestV1 {
                snapshot: stale,
                ..navigation
            }),
            None
        );
    }
}
