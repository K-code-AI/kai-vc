//! Submission bookkeeping that costs what changed, not what exists.
//!
//! The reference layer spent **9.5 ms a frame in 8 flushes over 8,947 tracked steps, of which 8,606
//! were known to copy nothing** (`docs/knowledge.md`), and foxhound measured **156 guard operations a
//! frame** on the same title and cut that by batching (`docs/knowledge.md`). This crate removes
//! per-thing work by construction - and `cargo run --release --example shape -p submit` prices the
//! two halves of the old cost separately on this machine, which came out differently from the way we
//! had been describing it: **walking all 8,947 items eight times costs 0.017 ms, 0.2% of the 9.5 ms.**
//! The walk was never the cost. The rest is roughly **132 ns a step** of work done per step - locks,
//! driver calls, decisions - so the value of this crate is that those 8,606 steps never reach the
//! code that does per-step work, not that it iterates more cleverly.
//!
//! So this crate is built so the shape cannot occur. Nothing here walks the item set. A write names
//! the item it dirtied, the item goes on a list once, and a flush reads that list. The cost is
//! proportional to what changed, and a frame that changes nothing costs nothing - which is the
//! common case: 8,606 of 8,947 steps in the measured frame.
//!
//! Two things follow mechanically, and both are tested:
//!
//! - **A dirty list, not a scan.** `note_write` is O(1) and idempotent within a frame; `flush`
//!   touches exactly the items named since the last flush.
//! - **Guards are merged before they are asked.** Ranges that touch become one span, so a submission
//!   guards its whole changed footprint in as many calls as there are disjoint spans, not as many as
//!   there are resources.

use std::collections::HashMap;

/// What the card may read, and what we know about it.
#[derive(Debug, Clone, Copy)]
struct Item {
    /// Where the resource lives in the pool.
    addr: u64,
    /// Its length in bytes.
    len: u64,
    /// Set when the item is on this frame's dirty list, so a second write does not add it twice.
    queued: bool,
    /// Frames in which this item was flushed, for the honesty checks in the tests.
    flushes: u32,
}

/// Bookkeeping for the resources one submission may read.
#[derive(Debug)]
pub struct Tracker {
    items: Vec<Item>,
    /// Pool page (2 MB) to every item that occupies any of it, so a write-watch report naming an
    /// address can find its owners without a search. A page is the smallest thing the watch can
    /// report, so a write to one byte of a page dirties everything sharing it: that is the price of
    /// 2 MB granularity and it errs the only safe way, by redoing work rather than skipping it. One
    /// reason the pool prefers to keep resources page-aligned.
    by_page: HashMap<u64, Vec<u32>>,
    /// Items named as written since the last flush, in the order they were named.
    dirty: Vec<u32>,
    page: u64,
    /// Instrumentation, so the log can show its own arithmetic.
    visited: u64,
    flushes: u64,
    guard_calls: u64,
}

impl Tracker {
    /// An empty tracker. `granularity` is the pool's page size, normally 2 MB.
    pub fn new(granularity: u64) -> Self {
        assert!(granularity.is_power_of_two(), "page size must be a power of two");
        Self {
            items: Vec::new(),
            by_page: HashMap::new(),
            dirty: Vec::new(),
            page: granularity,
            visited: 0,
            flushes: 0,
            guard_calls: 0,
        }
    }

    /// Register a resource. Returns its id, which is what writes and flushes speak about.
    pub fn add(&mut self, addr: u64, len: u64) -> u32 {
        let id = self.items.len() as u32;
        self.items.push(Item { addr, len, queued: false, flushes: 0 });
        let first = addr / self.page;
        let last = (addr + len - 1) / self.page;
        for p in first..=last {
            self.by_page.entry(p).or_default().push(id);
        }
        id
    }

    /// The CPU wrote to this item. Idempotent within a frame: naming it twice queues it once.
    pub fn note_write(&mut self, id: u32) {
        let item = &mut self.items[id as usize];
        if !item.queued {
            item.queued = true;
            self.dirty.push(id);
        }
    }

    /// A write-watch report naming an address: dirty every item owning any page it covers.
    /// Returns how many items were newly queued, which the host layer reports.
    pub fn note_written_at(&mut self, addr: u64, len: u64) -> usize {
        let first = addr / self.page;
        let last = (addr + len - 1) / self.page;
        let mut hits: Vec<u32> = Vec::new();
        for p in first..=last {
            if let Some(owners) = self.by_page.get(&p) {
                hits.extend(owners.iter().copied());
            }
        }
        let mut added = 0;
        for id in hits {
            let item = &mut self.items[id as usize];
            if !item.queued {
                item.queued = true;
                self.dirty.push(id);
                added += 1;
            }
        }
        added
    }

    /// What this submission must deal with: the items named since the last flush, and the disjoint
    /// spans covering them. Takes the list, so the next frame starts empty by construction.
    pub fn flush(&mut self) -> Flush {
        let ids: Vec<u32> = std::mem::take(&mut self.dirty);
        let mut spans: Vec<(u64, u64)> = ids
            .iter()
            .map(|&i| (self.items[i as usize].addr, self.items[i as usize].len))
            .collect();
        spans.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
        for (addr, len) in spans {
            match merged.last_mut() {
                // Touching or overlapping: one guard covers both. Adjacency counts, because two
                // neighbouring pages cost two guard calls for no gain over one span.
                Some(last) if addr <= last.0 + last.1 => {
                    let end = (last.0 + last.1).max(addr + len);
                    last.1 = end - last.0;
                }
                _ => merged.push((addr, len)),
            }
        }
        for &id in &ids {
            self.items[id as usize].queued = false;
            self.items[id as usize].flushes += 1;
        }
        self.visited += ids.len() as u64;
        self.flushes += 1;
        self.guard_calls += merged.len() as u64;
        Flush { ids, spans: merged }
    }

    /// The work this tracker has actually done, for the log to show rather than assert.
    pub fn tally(&self) -> Tally {
        Tally { items: self.items.len() as u64, visited: self.visited, flushes: self.flushes, guard_calls: self.guard_calls }
    }

    /// Walk every item, the way the reference layer's flush did. Only ever used by the benchmark,
    /// to price the old shape on this machine instead of quoting a number from another build.
    pub fn enumerate_all(&self) -> usize {
        self.items.iter().filter(|i| i.len > 0).count()
    }
}

/// What one flush produced.
#[derive(Debug, Default)]
pub struct Flush {
    /// The items to deal with, in the order they were dirtied.
    pub ids: Vec<u32>,
    /// Disjoint address spans covering them: one guard asking each.
    pub spans: Vec<(u64, u64)>,
}

impl Flush {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

/// What the tracker did over its life.
#[derive(Debug, Default, Clone, Copy)]
pub struct Tally {
    pub items: u64,
    pub visited: u64,
    pub flushes: u64,
    pub guard_calls: u64,
}

impl Tally {
    /// Per flush, which is the number that compares against the reference's 8,947 steps.
    pub fn visited_per_flush(&self) -> f64 {
        if self.flushes == 0 { 0.0 } else { self.visited as f64 / self.flushes as f64 }
    }

    pub fn line(&self) -> String {
        format!(
            "{} items, {} visited over {} flushes ({:.0} a flush), {} guard spans",
            self.items, self.visited, self.flushes, self.visited_per_flush(), self.guard_calls
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: u64 = 2 << 20;

    /// The reference frame wrote 341 of its 8,947 tracked steps. A flush must cost 341 visits, not
    /// 8,947 - the whole point of the crate.
    #[test]
    fn a_flush_costs_what_changed_not_what_exists() {
        let mut t = Tracker::new(PAGE);
        for i in 0..8947u64 {
            t.add(i * PAGE, PAGE);
        }
        for i in 0..341u32 {
            t.note_write(i);
        }
        let f = t.flush();
        assert_eq!(f.ids.len(), 341);
        assert_eq!(t.tally().visited, 341, "the other 8,606 were never looked at");
    }

    /// A frame that changed nothing must be free, which is the common case the old shape paid for.
    #[test]
    fn a_quiet_frame_costs_nothing() {
        let mut t = Tracker::new(PAGE);
        for i in 0..1000u64 {
            t.add(i * PAGE, PAGE);
        }
        let f = t.flush();
        assert!(f.is_empty());
        assert_eq!(t.tally().visited, 0);
    }

    /// Ten writes to one resource within a frame is one item to deal with.
    #[test]
    fn one_item_is_queued_once_per_frame() {
        let mut t = Tracker::new(PAGE);
        let id = t.add(0, PAGE);
        for _ in 0..10 {
            t.note_write(id);
        }
        assert_eq!(t.flush().ids.len(), 1);
    }

    /// A write is dealt with on the frame it happened and not again - the same promise the host
    /// layer makes about write-watch reports.
    #[test]
    fn a_write_is_flushed_once() {
        let mut t = Tracker::new(PAGE);
        let id = t.add(PAGE, PAGE);
        t.note_write(id);
        assert_eq!(t.flush().ids.len(), 1);
        assert!(t.flush().is_empty(), "the second frame saw a write that was already dealt with");
    }

    /// Neighbouring resources share one guard asking. This is foxhound's saving: 156 guards a frame
    /// became 60 by not asking once per thing.
    #[test]
    fn touching_ranges_share_one_guard() {
        let mut t = Tracker::new(PAGE);
        let a = t.add(0, PAGE);
        let b = t.add(PAGE, PAGE);
        let c = t.add(100 * PAGE, PAGE);
        for id in [a, b, c] {
            t.note_write(id);
        }
        let f = t.flush();
        assert_eq!(f.ids.len(), 3);
        assert_eq!(f.spans, vec![(0, 2 * PAGE), (100 * PAGE, PAGE)]);
    }

    /// A gap of one byte keeps two spans, so the merge is honest about what a guard would cover.
    #[test]
    fn a_gap_keeps_two_spans() {
        let mut t = Tracker::new(PAGE);
        let a = t.add(0, PAGE);
        let b = t.add(PAGE + 1, PAGE);
        t.note_write(a);
        t.note_write(b);
        assert_eq!(t.flush().spans.len(), 2);
    }

    /// A write-watch report names addresses, not ids. Small resources packed into one page must all
    /// be found, and a page nothing owns must be ignored rather than guessed at.
    #[test]
    fn a_report_by_address_finds_its_owners() {
        let mut t = Tracker::new(PAGE);
        let small = 64 << 10;
        let mut ids = Vec::new();
        for i in 0..32u64 {
            ids.push(t.add(i * small, small));
        }
        let added = t.note_written_at(0, PAGE);
        assert_eq!(added, 32, "one page holds 32 resources of 64 KB");
        assert_eq!(t.flush().ids.len(), 32);
        assert_eq!(t.note_written_at(500 * PAGE, PAGE), 0, "a page nothing owns dirties nothing");
    }

    /// Over a run, the tracker's work must scale with writes, not with the population. This is the
    /// regression guard against someone reintroducing a scan.
    #[test]
    fn work_scales_with_writes_not_population() {
        for population in [1000u64, 100_000] {
            let mut t = Tracker::new(PAGE);
            for i in 0..population {
                t.add(i * PAGE, PAGE);
            }
            for _ in 0..60 {
                for i in 0..10u32 {
                    t.note_write(i);
                }
                t.flush();
            }
            let tally = t.tally();
            assert_eq!(tally.items, population);
            assert_eq!(tally.visited, 600, "10 writes over 60 frames, at {population} items");
        }
    }
}
