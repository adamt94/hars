//! What one ordinary MQTT reading costs in allocations: a QoS 0
//! message of one byte, for a discovered entity with no template,
//! that changes nothing (the same value again). The routing from the
//! socket to the entity is the hot path PERF.md's rules are about.
//!
//! Its own test binary, so its counting allocator sees only this test
//! (as `ha-core`'s `template_memory.rs`).

// The counting allocator must implement `GlobalAlloc`, an unsafe trait; it
// only forwards to the system allocator and counts. Test code only.
#![allow(unsafe_code)]

#[path = "support/mqtt.rs"]
mod mqtt;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: forwarded unchanged to the system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: forwarded unchanged to the system allocator.
        unsafe { System.realloc(p, layout, new) }
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged to the system allocator.
        unsafe { System.dealloc(p, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

// Don't charge a batch for discovery subscriptions from an earlier feed
// firing after the 500 ms debounce on a busy machine.
#[tokio::test(start_paused = true)]
async fn a_reading_that_changes_nothing_allocates_nothing() {
    let n = 10_000;
    for domain in [
        "sensor",
        "trigger_filter",
        "select",
        "number",
        "lock",
        "cover",
        "cover_position",
        "fan",
        "fan_percentage",
        "climate",
        "light_brightness",
        "light_template_raw",
    ] {
        let mut feed = mqtt::Feed::new(domain, n).await;
        let before = ALLOCATIONS.load(Ordering::Relaxed);
        feed.send().await;
        let allocations = ALLOCATIONS.load(Ordering::Relaxed) - before;
        eprintln!(
            "{domain}: {allocations} allocations for {n} readings that changed nothing and one that did"
        );
        // The one changed write (its state, event and attributes) and the
        // reads' buffer growing are all that may allocate.
        assert!(allocations < 100, "{domain}: {allocations} allocations");
    }
}
