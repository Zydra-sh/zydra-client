// SPDX-License-Identifier: AGPL-3.0-only
//! An agent's text can be as large and as awkward as it likes: what it
//! costs the desktop to compare and lay out stays bounded.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use zydra_ui::diff::{Change, counts, diff};

static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

/// The system's allocator, counting what is in use and the most there was.
struct Counting;

// SAFETY: every call goes to `System` as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = NOW.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(now, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// One measurement at a time.
static ALONE: Mutex<()> = Mutex::new(());

/// What `work` gives, the most memory it held at once and its time.
fn measured<T>(name: &str, work: impl FnOnce() -> T) -> (T, usize, Duration) {
    let before = NOW.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let started = Instant::now();
    let out = work();
    let (peak, time) = (PEAK.load(Ordering::Relaxed).saturating_sub(before), started.elapsed());
    println!("{name}: peak {:.1} MB, {:.1} ms", peak as f64 / 1e6, time.as_secs_f64() * 1e3);
    (out, peak, time)
}

/// agentd's cap on a side of a diff is 64 KiB. A new file, one of very
/// short lines, two texts with nothing in common, two that differ all
/// over and two long unlike lines each stay under 32 MB and well under a
/// second in a debug build.
#[test]
fn a_diff_of_any_texts_stays_small_and_quick() {
    let _alone = ALONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let csv: String = (0..6500).map(|n| format!("{n},a,b\n")).collect();
    let tiny = "a\n".repeat(32_000);
    let (odd, even): (String, String) = ((0..8000).map(|n| format!("o{n}\n")).collect(), (0..8000).map(|n| format!("e{n}\n")).collect());
    let every_other = |mark: &str| -> String { (0..9000).map(|n| if n % 3 == 0 { format!("{mark}{n}\n") } else { "same\n".to_owned() }).collect() };
    let words = |mark: &str| -> String { (0..9000).map(|n| format!("{mark}{n} ")).collect() };
    let cases: [(&str, Option<String>, String, (usize, usize)); 6] = [
        ("a new file of 6,500 lines", None, csv, (6500, 0)),
        ("a new file of 32,000 lines", None, tiny.clone(), (32_000, 0)),
        ("a removed file of 32,000 lines", Some(tiny), String::new(), (0, 32_000)),
        ("8,000 lines against 8,000 others", Some(odd), even, (8000, 8000)),
        ("a change in every third line", Some(every_other("x")), every_other("y"), (3000, 3000)),
        ("one long line against another", Some(words("x")), words("y"), (1, 1)),
    ];
    for (name, old, new, changed) in cases {
        let (hunks, peak, time) = measured(name, || diff(old.as_deref(), &new, 3));
        let (added, removed) = counts(&hunks);
        assert!(added >= changed.0 && removed >= changed.1 && added - changed.0 == removed - changed.1, "{name}: +{added} -{removed}");
        assert!(peak < 32 << 20, "{name}: {peak} bytes at once");
        assert!(time < Duration::from_secs(2), "{name}: {time:?}");
    }
}

/// What two texts begin and end with is never part of a change, however
/// much differs between.
#[test]
fn a_rewritten_middle_keeps_the_lines_around_it() {
    let _alone = ALONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let text = |mark: &str| -> String { format!("first\nsecond\n{}last\n", (0..5000).map(|n| format!("{mark}{n}\n")).collect::<String>()) };
    let hunks = diff(Some(&text("old")), &text("new"), 3);
    let lines: Vec<_> = hunks.iter().flatten().collect();
    assert_eq!(counts(&hunks), (5000, 5000));
    assert_eq!((lines[0].text.as_str(), lines[0].change), ("first", Change::Same));
    assert_eq!((lines.last().unwrap().text.as_str(), lines.last().unwrap().change), ("last", Change::Same));
}
