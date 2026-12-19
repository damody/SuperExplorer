//! Edge and corner resize handles for client-side decorated windows.
//!
//! Compositors without server-side decorations (GNOME on Wayland) give a borderless surface, so
//! the app has to start interactive resizes itself. With server decorations the window manager's
//! frame does it and no handle is rendered.

use gpui::{
    AnyElement, CursorStyle, Decorations, MouseButton, ResizeEdge, Tiling, Window, div, prelude::*,
    px,
};

/// Thickness of the strip along each edge that starts a resize.
const EDGE_GRIP: f32 = 5.0;
/// Side of the square in each corner that starts a diagonal resize.
const CORNER_GRIP: f32 = 12.0;

const EDGES: [ResizeEdge; 8] = [
    ResizeEdge::Top,
    ResizeEdge::Bottom,
    ResizeEdge::Left,
    ResizeEdge::Right,
    ResizeEdge::TopLeft,
    ResizeEdge::TopRight,
    ResizeEdge::BottomLeft,
    ResizeEdge::BottomRight,
];

/// Edges that can be dragged for the given decoration state. Tiled edges are pinned by the
/// compositor, and a maximized or fullscreen window has none.
pub(crate) fn resizable_edges(
    decorations: Decorations,
    maximized: bool,
    fullscreen: bool,
) -> Vec<ResizeEdge> {
    let Decorations::Client { tiling } = decorations else {
        return Vec::new();
    };
    if maximized || fullscreen {
        return Vec::new();
    }
    EDGES
        .into_iter()
        .filter(|edge| !touches_tiled_side(*edge, tiling))
        .collect()
}

fn touches_tiled_side(edge: ResizeEdge, tiling: Tiling) -> bool {
    let (top, bottom, left, right) = match edge {
        ResizeEdge::Top => (true, false, false, false),
        ResizeEdge::Bottom => (false, true, false, false),
        ResizeEdge::Left => (false, false, true, false),
        ResizeEdge::Right => (false, false, false, true),
        ResizeEdge::TopLeft => (true, false, true, false),
        ResizeEdge::TopRight => (true, false, false, true),
        ResizeEdge::BottomLeft => (false, true, true, false),
        ResizeEdge::BottomRight => (false, true, false, true),
    };
    (top && tiling.top)
        || (bottom && tiling.bottom)
        || (left && tiling.left)
        || (right && tiling.right)
}

fn cursor_for(edge: ResizeEdge) -> CursorStyle {
    match edge {
        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
    }
}

fn handle_id(edge: ResizeEdge) -> &'static str {
    match edge {
        ResizeEdge::Top => "window-resize-top",
        ResizeEdge::Bottom => "window-resize-bottom",
        ResizeEdge::Left => "window-resize-left",
        ResizeEdge::Right => "window-resize-right",
        ResizeEdge::TopLeft => "window-resize-top-left",
        ResizeEdge::TopRight => "window-resize-top-right",
        ResizeEdge::BottomLeft => "window-resize-bottom-left",
        ResizeEdge::BottomRight => "window-resize-bottom-right",
    }
}

fn handle(edge: ResizeEdge) -> AnyElement {
    let grip = div()
        .id(handle_id(edge))
        .debug_selector(|| handle_id(edge).to_owned())
        .absolute()
        .occlude()
        .cursor(cursor_for(edge))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            window.start_window_resize(edge);
        });
    let (edge_grip, corner_grip) = (px(EDGE_GRIP), px(CORNER_GRIP));
    // Edge strips stop short of the corners so the corner squares own the diagonal cursor.
    match edge {
        ResizeEdge::Top => grip.top_0().left(corner_grip).right(corner_grip).h(edge_grip),
        ResizeEdge::Bottom => grip.bottom_0().left(corner_grip).right(corner_grip).h(edge_grip),
        ResizeEdge::Left => grip.left_0().top(corner_grip).bottom(corner_grip).w(edge_grip),
        ResizeEdge::Right => grip.right_0().top(corner_grip).bottom(corner_grip).w(edge_grip),
        ResizeEdge::TopLeft => grip.top_0().left_0().size(corner_grip),
        ResizeEdge::TopRight => grip.top_0().right_0().size(corner_grip),
        ResizeEdge::BottomLeft => grip.bottom_0().left_0().size(corner_grip),
        ResizeEdge::BottomRight => grip.bottom_0().right_0().size(corner_grip),
    }
    .into_any_element()
}

/// Resize handles for the window's current decoration state, to be layered above the content.
pub(crate) fn window_resize_handles(window: &Window) -> Vec<AnyElement> {
    resizable_edges(
        window.window_decorations(),
        window.is_maximized(),
        window.is_fullscreen(),
    )
    .into_iter()
    .map(handle)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_decorations_leave_resizing_to_the_window_manager() {
        assert!(resizable_edges(Decorations::Server, false, false).is_empty());
    }

    #[test]
    fn floating_client_decorated_window_resizes_from_all_edges_and_corners() {
        let edges = resizable_edges(
            Decorations::Client {
                tiling: Tiling::default(),
            },
            false,
            false,
        );
        assert_eq!(edges.len(), 8);
        for edge in EDGES {
            assert!(edges.contains(&edge));
        }
    }

    #[test]
    fn maximized_or_fullscreen_window_has_no_handles() {
        let decorations = Decorations::Client {
            tiling: Tiling::default(),
        };
        assert!(resizable_edges(decorations, true, false).is_empty());
        assert!(resizable_edges(decorations, false, true).is_empty());
    }

    #[test]
    fn tiled_sides_and_their_corners_are_not_draggable() {
        let edges = resizable_edges(
            Decorations::Client {
                tiling: Tiling {
                    top: true,
                    left: true,
                    right: false,
                    bottom: true,
                },
            },
            false,
            false,
        );
        assert_eq!(edges, vec![ResizeEdge::Right]);
    }
}
