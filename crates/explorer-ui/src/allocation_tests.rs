//! Upper bounds on the heap allocations of the hot UI paths, so per-frame and per-row churn
//! cannot creep back in.
//!
//! The counters are thread-local, so tests running in parallel do not disturb each other.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use gpui::AppContext as _;

use crate::ui_latency_tests::{build_fixture, complete_load, fixture_entry, open_root};

struct CountingAllocator;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

fn record() {
    // A thread being torn down can still allocate; it is never the one being measured.
    if COUNTING.try_with(Cell::get).unwrap_or(false) {
        COUNT.with(|count| count.set(count.get() + 1));
    }
}

#[allow(unsafe_code, reason = "a global allocator is an unsafe trait")]
// SAFETY: every call forwards unchanged to the system allocator.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record();
        // SAFETY: forwarded under the caller's contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record();
        // SAFETY: forwarded under the caller's contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: forwarded under the caller's contract.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record();
        // SAFETY: forwarded under the caller's contract.
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Runs `work` and fails when the current thread allocated more than `limit` times.
fn assert_allocations<T>(label: &str, limit: usize, work: impl FnOnce() -> T) -> T {
    COUNT.set(0);
    COUNTING.set(true);
    let result = work();
    COUNTING.set(false);
    let count = COUNT.get();
    println!("{label}: {count} allocations (limit {limit})");
    assert!(
        count <= limit,
        "{label} made {count} allocations, more than its limit of {limit}"
    );
    result
}

/// One full redraw of a Details window over 10,000 rows (about 57 realized) and 200 bookmarks.
#[gpui::test]
fn frame_allocations_stay_bounded(cx: &mut gpui::TestAppContext) {
    let fx = build_fixture();
    let window: gpui::AnyWindowHandle = open_root(cx, &fx.state).into();
    for _ in 0..4 {
        cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .expect("warm-up frame");
        cx.run_until_parked();
    }
    cx.update_window(window, |root, window, cx| {
        let root = root.downcast::<crate::ExplorerRoot>().expect("root");
        root.update(cx, |_, cx| cx.notify());
        assert_allocations("frame", 14_500, || window.draw(cx).clear(cx));
    })
    .expect("measured frame");
}

#[test]
fn state_and_directory_allocations_stay_bounded() {
    let fx = build_fixture();
    // Every frame clones the state; bookmarks, columns and listings must be shared by it.
    let mut state = assert_allocations("state clone", 120, || fx.state.clone());
    assert_allocations("cached presentation", 0, || state.directory_presentation());

    let location = explorer_model::LocationDescriptor::file_system(r"C:\fixture\again");
    let entries: Vec<_> = (0..10_000)
        .map(|index| fixture_entry(r"C:\fixture\again", index))
        .collect();
    let command = state
        .begin_active_navigation(location.clone(), false)
        .expect("navigation");
    // Four of the five allocations per row are the fixture copying its own batches.
    assert_allocations("load 10,000 rows", 51_000, || {
        complete_load(&mut state, &command, &location, entries);
    });
    assert_allocations("sort 10,000 rows", 100, || state.directory_presentation());
}
