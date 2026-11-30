//! What the reference layer's flush shape costs, priced on this machine rather than quoted.
//!
//!     cargo run --release --example shape -p submit
//!
//! The reference spent **9.5 ms a frame in 8 flushes over 8,947 tracked steps, 8,606 of which were
//! known to copy nothing**. This builds a population of that size and runs it two ways over 300
//! frames: the old way, where every flush walks every item asking whether it changed, and this
//! crate's way, where a flush reads the list of what was named as written.
//!
//! The old way is emulated as a flag check per item, which is the *cheapest possible* version of it:
//! the real flush also took locks (the run showed ~370 lock acquisitions a frame on the submitting
//! thread) and asked the driver about each step. So the ratio here is a floor on the saving, and the
//! gap between this measurement and 9.5 ms is the work beyond the walk itself.

use std::hint::black_box;
use std::time::Instant;
use submit::Tracker;

const PAGE: u64 = 2 << 20;
const ITEMS: u64 = 8947;
const WRITTEN: u32 = 341;
const FLUSHES: usize = 8;
const FRAMES: usize = 300;

fn median(v: &mut Vec<u64>) -> u64 {
    v.sort_unstable();
    v[v.len() / 2]
}

fn main() {
    let mut tracker = Tracker::new(PAGE);
    for i in 0..ITEMS {
        tracker.add(i * PAGE, PAGE);
    }

    // The old shape: a flush that looks at everything. Run first so it is not warmed by the other.
    let mut old = Vec::with_capacity(FRAMES);
    for _ in 0..FRAMES {
        let start = Instant::now();
        for _ in 0..FLUSHES {
            let mut touched = 0usize;
            for id in 0..ITEMS as u32 {
                // Ask about every item, as the reference did, and find that almost none changed.
                if black_box(id) < WRITTEN / FLUSHES as u32 {
                    touched += 1;
                }
            }
            black_box(touched);
        }
        old.push(start.elapsed().as_nanos() as u64);
    }

    // This crate's shape: writes name themselves, flushes read the list. Two write patterns, because
    // the first version of this benchmark generated consecutive ids, so every flush's writes landed
    // next to each other and merged into one guard span - a best case reported as if it were
    // typical. Real writes are neither.
    let mut runs = Vec::new();
    for (label, scattered) in [("writes in a run", false), ("writes scattered", true)] {
        let mut took = Vec::with_capacity(FRAMES);
        let mut spans = 0usize;
        for frame in 0..FRAMES {
            let start = Instant::now();
            for f in 0..FLUSHES {
                for i in 0..(WRITTEN as usize / FLUSHES) {
                    let id = if scattered {
                        (frame * 7 + f * 13 + i * 211) % ITEMS as usize
                    } else {
                        (frame * 7 + f * 13 + i) % ITEMS as usize
                    };
                    tracker.note_write(id as u32);
                }
                spans += tracker.flush().spans.len();
            }
            took.push(start.elapsed().as_nanos() as u64);
        }
        runs.push((label, median(&mut took), spans / FRAMES));
    }

    let old_ms = median(&mut old) as f64 / 1e6;

    println!("the reference frame's shape, {ITEMS} items, {WRITTEN} of them written, {FLUSHES} flushes");
    println!();
    println!("  walk everything, the old shape    median {old_ms:>7.3} ms a frame");
    // `runs` holds nanoseconds; every figure printed beside it is in milliseconds. The first version
    // printed the raw nanoseconds as milliseconds, which is the third wrong unit factor this session
    // and the reason every cost in this file now says in its name what unit it is in.
    let mut worst_ns = 0u64;
    for (label, ns, spans) in &runs {
        worst_ns = worst_ns.max(*ns);
        println!("  read what changed ({label:<14}) median {:>7.3} ms a frame   {spans} guard spans a frame",
            *ns as f64 / 1e6);
    }
    let new_ms = worst_ns as f64 / 1e6;
    println!("  ratio against the old walk        {:.0}x on the worse pattern", old_ms / new_ms);
    println!();
    println!("  the reference's flush measured 9.5 ms, and the bare walk is {old_ms:.3} ms of it:");
    println!("  {:.1}% of the 9.5 ms. Walking 8,947 items is not what cost them - {:.0} ns a step",
        old_ms / 9.5 * 100.0,
        (9.5 - old_ms) * 1e6 / (FLUSHES * ITEMS as usize) as f64);
    println!("  was spent per step, which is where the next measurement has to point.");
    println!();
    println!("  against a 33.3 ms frame at 30 fps, this crate's bookkeeping is {:.3}%",
        new_ms / 33.3 * 100.0);
}
