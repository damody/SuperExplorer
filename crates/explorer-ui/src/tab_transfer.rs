//! Window-to-window tab moves use a receipt before removing the source tab.

use std::collections::HashMap;

use explorer_model::{PersistedTab, SessionResetScope, TabCloseOutcome, TabId};
use gpui::{AnyWindowHandle, Context, Window, point, px};

use crate::{ExplorerRoot, PointerCaptureSession};

pub enum TabTransferEvent {
    Incoming {
        ticket: u128,
        tab: Box<PersistedTab>,
        /// Release coordinates in the destination's logical client pixels.
        drop_client_point: Option<(f32, f32)>,
    },
    Finished {
        ticket: u128,
        accepted: bool,
    },
}

pub trait TabTransferPort {
    fn preview(&mut self, title: &str, can_show_content: bool, client_point: (i32, i32));
    fn clear_preview(&mut self);
    /// The release point is in the source window's physical client pixels.
    fn send(&mut self, tab: &PersistedTab, client_point: (i32, i32)) -> Option<u128>;
    fn drain(&mut self) -> Vec<TabTransferEvent>;
    fn respond(&mut self, ticket: u128, accepted: bool);
}

pub(crate) struct TabTransferState {
    port: Box<dyn TabTransferPort>,
    drag: Option<WindowTabDrag>,
    outgoing: HashMap<u128, PersistedTab>,
    pub(crate) retired: bool,
}

struct WindowTabDrag {
    tab_id: TabId,
    capture: Box<dyn PointerCaptureSession>,
    title: String,
}

impl ExplorerRoot {
    pub fn attach_tab_transfer(&mut self, port: Box<dyn TabTransferPort>) {
        self.tab_transfer = Some(TabTransferState {
            port,
            drag: None,
            outgoing: HashMap::new(),
            retired: false,
        });
    }

    pub(crate) fn begin_window_tab_drag(&mut self, tab_id: TabId, window: &Window) {
        if self.tab_transfer.is_none() {
            return;
        }
        self.cancel_window_tab_drag();
        let capture = self.acquire_pointer_capture(window);
        let title = self
            .state
            .tabs()
            .tabs()
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| tab.history.current())
            .map(|entry| entry.display_title.clone())
            .unwrap_or_else(|| self.state.catalog().t("chrome-untitled"));
        if let Some(transfer) = &mut self.tab_transfer {
            transfer.drag = capture.map(|capture| WindowTabDrag {
                tab_id,
                capture,
                title,
            });
        }
    }

    pub(crate) fn update_window_tab_drag(&mut self, client_point: Option<(i32, i32)>) {
        let Some(transfer) = &mut self.tab_transfer else {
            return;
        };
        let Some(drag) = &transfer.drag else { return };
        if let Some(point) = client_point {
            transfer.port.preview(
                &drag.title,
                drag.tab_id == self.state.tabs().active_tab_id(),
                point,
            );
        } else {
            transfer.port.clear_preview();
        }
    }

    pub(crate) fn cancel_window_tab_drag(&mut self) -> bool {
        let Some(transfer) = &mut self.tab_transfer else {
            return false;
        };
        transfer.port.clear_preview();
        transfer.drag.take().is_some()
    }

    pub(crate) fn finish_window_tab_drag(
        &mut self,
        client_point: (i32, i32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(transfer) = &mut self.tab_transfer else {
            return;
        };
        let Some(WindowTabDrag {
            tab_id, capture, ..
        }) = transfer.drag.take()
        else {
            return;
        };
        transfer.port.clear_preview();
        drop(capture);
        if transfer.outgoing.values().any(|tab| tab.tab_id == tab_id) {
            return;
        }
        self.sync_active_file_scroll();
        let Some(tab) = self
            .state
            .tabs()
            .tabs()
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| PersistedTab::from_runtime(tab).ok())
        else {
            return;
        };
        let Some(transfer) = &mut self.tab_transfer else {
            return;
        };
        if let Some(ticket) = transfer.port.send(&tab, client_point) {
            transfer.outgoing.insert(ticket, tab);
            cx.stop_active_drag(window);
            cx.notify();
        }
    }

    pub(crate) fn pump_window_tab_transfer(
        &mut self,
        window_handle: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mut transfer) = self.tab_transfer.take() else {
            return false;
        };
        if transfer
            .drag
            .as_ref()
            .is_some_and(|drag| !drag.capture.is_owned())
        {
            transfer.drag.take();
            transfer.port.clear_preview();
        }
        let mut changed = false;
        // Resolve all positions against the same painted layout before inserting any arrivals.
        let planned: Vec<_> = transfer
            .port
            .drain()
            .into_iter()
            .map(|event| {
                let anchor = match &event {
                    TabTransferEvent::Incoming {
                        drop_client_point: Some(position),
                        ..
                    } => self.transferred_tab_anchor(*position),
                    _ => None,
                };
                (event, anchor)
            })
            .collect();
        for (event, anchor) in planned {
            match event {
                TabTransferEvent::Incoming { ticket, tab, .. } => {
                    let received = self.state.receive_transferred_tab(&tab, anchor);
                    if received {
                        self.sync_active_file_scroll();
                        self.reset_search_input(String::new(), cx);
                        self.submit_active_location_load();
                        changed = true;
                    }
                    transfer.port.respond(ticket, received);
                }
                TabTransferEvent::Finished { ticket, accepted } => {
                    let Some(tab) = transfer.outgoing.remove(&ticket) else {
                        continue;
                    };
                    if !accepted
                        || !self.state.tabs().tabs().iter().any(|current| {
                            current.id == tab.tab_id
                                && PersistedTab::from_runtime(current)
                                    .as_ref()
                                    .is_ok_and(|current| current == &tab)
                        })
                    {
                        continue;
                    }
                    let last = self.state.tabs().tabs().len() == 1;
                    let was_active = self.state.tabs().active_tab_id() == tab.tab_id;
                    if last
                        && self.session_reset_observer.as_ref().is_some_and(|reset| {
                            !reset(SessionResetScope::Window(
                                explorer_model::PersistedWindowId::new(self.closed_window_id),
                            ))
                        })
                    {
                        continue;
                    }
                    match self.state.close_transferred_tab(tab.tab_id) {
                        TabCloseOutcome::CloseWindow => {
                            transfer.retired = true;
                            cx.defer(move |cx| {
                                let _ =
                                    window_handle.update(cx, |_, window, _| window.remove_window());
                            });
                            break;
                        }
                        TabCloseOutcome::Closed => {
                            if was_active {
                                self.sync_active_file_scroll();
                                if matches!(
                                    self.state.tabs().active_tab().search,
                                    explorer_model::TabSearchState::Idle
                                ) {
                                    self.reset_search_input(String::new(), cx);
                                }
                                self.submit_active_location_load();
                            }
                            changed = true;
                        }
                        TabCloseOutcome::NotFound => {}
                    }
                }
            }
        }
        if changed && !transfer.retired {
            self.submit_navigation_icon_loads();
            self.notify_durable_state();
        }
        self.tab_transfer = Some(transfer);
        changed
    }

    fn transferred_tab_anchor(&self, (x, y): (f32, f32)) -> Option<(TabId, bool)> {
        let cursor = point(px(x), px(y));
        let viewport = self.tab_scroll.bounds();
        if !viewport.contains(&cursor) {
            return None;
        }
        let offset = self.tab_scroll.offset();
        let mut row_end = None;
        for (index, tab) in self.state.tabs().tabs().iter().enumerate() {
            // The tracked strip lays out its tabs before the probe and new-tab button.
            let mut bounds = self.tab_scroll.bounds_for_item(index)?;
            bounds.origin += offset;
            if !viewport.intersects(&bounds)
                || cursor.y < bounds.top()
                || cursor.y >= bounds.bottom()
            {
                continue;
            }
            if cursor.x < bounds.center().x {
                return Some((tab.id, true));
            }
            row_end = Some((tab.id, false));
        }
        row_end
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        rc::Rc,
        sync::{Arc, Mutex},
    };

    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px, size};

    struct CapturedPointer;

    impl PointerCaptureSession for CapturedPointer {
        fn is_owned(&self) -> bool {
            true
        }
        fn cursor_client_position(&self) -> Option<(f32, f32)> {
            None
        }
        fn secondary_button_pressed(&self) -> bool {
            false
        }
    }

    #[derive(Default)]
    struct TransferProbe {
        sent: Vec<(PersistedTab, (i32, i32))>,
        incoming: Vec<TabTransferEvent>,
        preview: Option<(i32, i32)>,
    }

    struct ProbePort(Rc<RefCell<TransferProbe>>);

    impl TabTransferPort for ProbePort {
        fn preview(&mut self, _: &str, _: bool, client_point: (i32, i32)) {
            self.0.borrow_mut().preview = Some(client_point);
        }

        fn clear_preview(&mut self) {
            self.0.borrow_mut().preview = None;
        }

        fn send(&mut self, tab: &PersistedTab, client_point: (i32, i32)) -> Option<u128> {
            self.0.borrow_mut().sent.push((tab.clone(), client_point));
            Some(1)
        }

        fn drain(&mut self) -> Vec<TabTransferEvent> {
            std::mem::take(&mut self.0.borrow_mut().incoming)
        }

        fn respond(&mut self, _: u128, _: bool) {}
    }

    #[gpui::test]
    fn incoming_tabs_use_the_painted_tab_slot_and_append_outside_the_strip(
        cx: &mut TestAppContext,
    ) {
        let probe = Rc::new(RefCell::new(TransferProbe::default()));
        let port = ProbePort(Rc::clone(&probe));
        let window = cx.open_window(size(px(1120.0), px(720.0)), move |_, _| {
            let mut root = ExplorerRoot::new(crate::UiTokens::default());
            root.state.new_tab();
            root.attach_tab_transfer(Box::new(port));
            root
        });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        let original_tabs = window
            .read_with(&visual, |root, _| {
                root.state
                    .tabs()
                    .tabs()
                    .iter()
                    .map(|tab| tab.id)
                    .collect::<Vec<_>>()
            })
            .unwrap();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let active = visual
            .debug_bounds(crate::chrome::ACTIVE_TAB_ID)
            .expect("active tab");
        let send = |ticket, position, visual: &mut VisualTestContext| {
            let entry = explorer_model::HistoryEntry::new(
                explorer_model::LocationDescriptor::file_system(r"D:\incoming tab"),
                "Incoming tab",
            );
            let tab = PersistedTab::from_runtime(&explorer_model::TabState::new(entry)).unwrap();
            probe
                .borrow_mut()
                .incoming
                .push(TabTransferEvent::Incoming {
                    ticket,
                    tab: Box::new(tab),
                    drop_client_point: Some(position),
                });
            window
                .update(visual, |root, _, cx| {
                    assert!(root.pump_window_tab_transfer(window.into(), cx));
                    cx.notify();
                })
                .unwrap();
        };
        send(
            1,
            (
                f32::from(active.left()) + 12.0,
                f32::from(active.center().y),
            ),
            &mut visual,
        );
        window
            .read_with(&visual, |root, _| {
                let tabs = root.state.tabs().tabs();
                assert_eq!(tabs.len(), 3);
                assert_eq!(tabs[0].id, original_tabs[0]);
                assert_eq!(tabs[1].id, root.state.tabs().active_tab_id());
                assert_eq!(tabs[2].id, original_tabs[1]);
            })
            .unwrap();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let inserted = visual
            .debug_bounds(crate::chrome::ACTIVE_TAB_ID)
            .expect("newly inserted tab");
        send(
            2,
            (
                f32::from(inserted.right()) - 12.0,
                f32::from(inserted.center().y),
            ),
            &mut visual,
        );
        window
            .read_with(&visual, |root, _| {
                let tabs = root.state.tabs().tabs();
                assert_eq!(tabs.len(), 4);
                assert_eq!(tabs[2].id, root.state.tabs().active_tab_id());
                assert_eq!(tabs[3].id, original_tabs[1]);
            })
            .unwrap();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        send(3, (100.0, 200.0), &mut visual);
        window
            .read_with(&visual, |root, _| {
                let tabs = root.state.tabs().tabs();
                assert_eq!(tabs.len(), 5);
                assert_eq!(tabs[3].id, original_tabs[1]);
                assert_eq!(tabs[4].id, root.state.tabs().active_tab_id());
            })
            .unwrap();
    }

    #[gpui::test]
    fn incoming_tab_anchors_account_for_a_horizontally_scrolled_strip(cx: &mut TestAppContext) {
        let window = cx.open_window(size(px(720.0), px(480.0)), |_, _| {
            let mut root = ExplorerRoot::new(crate::UiTokens::default());
            for _ in 0..15 {
                root.state.new_tab();
            }
            root
        });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        let target = window
            .update(&mut visual, |root, _, cx| {
                let target = root.state.tabs().tabs()[10].id;
                assert!(root.state.activate_tab(target));
                root.tab_scroll.scroll_to_item(10);
                cx.notify();
                target
            })
            .unwrap();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let active = visual
            .debug_bounds(crate::chrome::ACTIVE_TAB_ID)
            .expect("scrolled active tab");
        window
            .read_with(&visual, |root, _| {
                assert!(root.tab_scroll.offset().x < px(0.0));
                let first_half = (
                    f32::from(active.left()) + 12.0,
                    f32::from(active.center().y),
                );
                assert_eq!(
                    root.transferred_tab_anchor(first_half),
                    Some((target, true))
                );
            })
            .unwrap();
    }

    #[gpui::test]
    fn incoming_tab_anchors_select_the_row_under_the_pointer(cx: &mut TestAppContext) {
        let window = cx.open_window(size(px(720.0), px(480.0)), |_, _| {
            let mut root = ExplorerRoot::new(crate::UiTokens::default());
            root.state.open_folder_options();
            root.state
                .update_folder_options(|settings| settings.multi_row_tabs = true);
            assert!(matches!(
                root.state.confirm_folder_options(),
                crate::state::FolderOptionsApplyResultV1::Applied { .. }
            ));
            for _ in 0..7 {
                root.state.new_tab();
            }
            root
        });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let target = window
            .update(&mut visual, |root, _, cx| {
                let first_row = root.tab_scroll.bounds_for_item(0).expect("first tab").top();
                let index = (1..root.state.tabs().tabs().len())
                    .find(|&index| {
                        root.tab_scroll
                            .bounds_for_item(index)
                            .is_some_and(|bounds| bounds.top() > first_row)
                    })
                    .expect("tab in second row");
                let target = root.state.tabs().tabs()[index].id;
                assert!(root.state.activate_tab(target));
                cx.notify();
                target
            })
            .unwrap();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let active = visual
            .debug_bounds(crate::chrome::ACTIVE_TAB_ID)
            .expect("active tab in second row");
        window
            .read_with(&visual, |root, _| {
                let point = (
                    f32::from(active.left()) + 12.0,
                    f32::from(active.center().y),
                );
                assert_eq!(root.transferred_tab_anchor(point), Some((target, true)));
            })
            .unwrap();
    }

    #[gpui::test]
    fn releasing_a_tab_outside_the_window_waits_for_the_destination(cx: &mut TestAppContext) {
        let probe = Rc::new(RefCell::new(TransferProbe::default()));
        let port = ProbePort(Rc::clone(&probe));
        let reset = Arc::new(Mutex::new(None));
        let retired_scope = Arc::clone(&reset);
        let window = cx.open_window(size(px(1120.0), px(720.0)), move |_, _| {
            let mut root = ExplorerRoot::new(crate::UiTokens::default());
            root.state.new_tab();
            root.attach_tab_transfer(Box::new(port));
            root.attach_pointer_capture_factory(Arc::new(|_| Some(Box::new(CapturedPointer))));
            root.closed_window_id = 42;
            root.attach_session_reset_observer(Arc::new(move |scope| {
                *retired_scope.lock().unwrap() = Some(scope);
                true
            }));
            root
        });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        let scale = visual.update(|window, _| window.scale_factor());
        let drag_tab_out = |visual: &mut VisualTestContext, reorder_on_return: bool| {
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let bounds = visual
                .debug_bounds(crate::chrome::ACTIVE_TAB_ID)
                .expect("active tab");
            let start = point(bounds.left() + px(40.0), bounds.center().y);
            let outside = point(px(-60.0), px(140.0));
            let mods = Modifiers::default();
            visual.simulate_mouse_down(start, MouseButton::Left, mods);
            visual.simulate_mouse_move(
                start + point(px(16.0), px(0.0)),
                Some(MouseButton::Left),
                mods,
            );
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.simulate_mouse_move(
                outside - point(px(22.0), px(17.0)),
                Some(MouseButton::Left),
                mods,
            );
            assert_eq!(
                probe.borrow().preview,
                Some((
                    (-82.0 * scale).round() as i32,
                    (123.0 * scale).round() as i32
                ))
            );
            if reorder_on_return {
                let strip = visual
                    .debug_bounds(crate::chrome::TAB_STRIP_ID)
                    .expect("tab strip");
                let before = point(strip.left() + px(40.0), start.y);
                visual.simulate_mouse_move(before, Some(MouseButton::Left), mods);
                assert_eq!(probe.borrow().preview, None);
                assert!(probe.borrow().sent.is_empty());
                window
                    .read_with(visual, |root, _| {
                        assert_eq!(
                            root.state.tabs().tabs()[0].id,
                            root.state.tabs().active_tab_id()
                        );
                    })
                    .unwrap();
                visual.update(|window, cx| window.draw(cx).clear(cx));
                visual.simulate_mouse_move(outside, Some(MouseButton::Left), mods);
                assert!(probe.borrow().preview.is_some());
            }
            visual.simulate_mouse_up(outside, MouseButton::Left, mods);
            assert_eq!(probe.borrow().preview, None);
        };
        let accept = |visual: &mut VisualTestContext| {
            probe
                .borrow_mut()
                .incoming
                .push(TabTransferEvent::Finished {
                    ticket: 1,
                    accepted: true,
                });
            window
                .update(visual, |root, _, cx| {
                    root.pump_window_tab_transfer(window.into(), cx)
                })
                .unwrap();
        };

        drag_tab_out(&mut visual, true);
        assert_eq!(probe.borrow().sent.len(), 1);
        assert_eq!(
            probe.borrow().sent[0].1,
            (
                (-60.0 * scale).round() as i32,
                (140.0 * scale).round() as i32
            ),
        );
        let tab_count = |visual: &VisualTestContext| {
            window
                .read_with(visual, |root, _| root.state.tabs().tabs().len())
                .unwrap()
        };
        assert_eq!(tab_count(&visual), 2);
        accept(&mut visual);
        assert_eq!(tab_count(&visual), 1);
        assert!(reset.lock().unwrap().is_none());

        drag_tab_out(&mut visual, false);
        assert_eq!(probe.borrow().sent.len(), 2);
        assert_eq!(tab_count(&visual), 1);
        accept(&mut visual);
        assert_eq!(
            *reset.lock().unwrap(),
            Some(SessionResetScope::Window(
                explorer_model::PersistedWindowId::new(42)
            ))
        );
        assert!(window.read_with(&visual, |_, _| ()).is_err());
    }
}
