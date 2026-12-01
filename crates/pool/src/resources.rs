//! Reserving and reclaiming space inside the pool.
//!
//! [`Registry`](crate::registry) answers "what is standing on these pages" and refuses a placement that
//! overlaps another. It does not *choose* an address, and the title-facing slots need both halves:
//! `CreatePlacedResource` hands us an address to honour, `XMemAlloc` asks us for one, and when the title frees
//! a range we need the resources that were standing there to stop existing — import and all. This module is
//! the chooser, sitting on the registry so that overlap is impossible by construction rather than by hope.
//!
//! # Two granularities, and why they are not the same number
//!
//! A placement starts on **64 KiB**, because that is what `GetResourceAllocationInfo` answers with: the title
//! is entitled to put the next resource 64 KiB after the last, and a layer that demanded more of the title
//! than it published would refuse the title's own correct requests at creation.
//!
//! The **watch** runs at 2 MiB, because that is a transparent huge page and the cost of write-protecting
//! memory is one fault per page touched. Nothing about the 2 MiB figure says a resource must start on one; it
//! says that a resource straddling a 2 MiB boundary costs two faults to watch instead of one. Keeping the two
//! numbers apart is the whole reason this module exists as its own file: they were conflated once in the
//! design, and the conflation only shows up as a first-launch refusal.

use crate::registry::{Kind, Refusal, Registry};

/// What a reservation is: where, how big, and which pages of it the watch will have to touch.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub id: u64,
    pub base: usize,
    pub len: usize,
    /// Index of the first watch page this resource touches.
    pub first_page: usize,
    /// How many watch pages it touches. One is the common case; two means the resource straddles a huge page
    /// and costs a second fault, which is the number `resident` prices.
    pub pages: usize,
}

/// Why a reservation did not happen.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// No free run of `need` bytes. Both numbers, because "out of memory" without them cannot be acted on:
    /// 4 KiB short of a hole and 4 GiB short of a full pool call for different responses.
    OutOfSpace { need: usize, largest: usize },
    /// The registry said no. Kept distinct rather than folded into `OutOfSpace`, because an overlap at an
    /// address the *title* chose is a different bug from an exhausted pool.
    Placed(Refusal),
}

/// First-fit over one range, with freed runs merged back.
///
/// First-fit rather than best-fit or an order-statistic tree because the pool's demand is not adversarial:
/// the title creates a few thousand resources over a level, and a scan over a sorted free list of that size
/// is cheaper than the bookkeeping it would save. If a profile ever says otherwise, the list is the only
/// thing that changes.
pub struct Resources {
    registry: Registry,
    /// Alignment a placement must respect — the number published to the title.
    place_align: usize,
    /// Granularity of the watch, which is a cost, not a constraint on placement.
    watch: usize,
    /// Free runs, sorted by address and never overlapping — merging on release is what keeps it so.
    free: Vec<(usize, usize)>,
    used: usize,
}

impl Resources {
    /// A pool laid out for a title that was told its resources start on
    /// [`xg::DEFAULT_RESOURCE_ALIGNMENT`] — the alignment device slot 25 answers with.
    ///
    /// This is the constructor the host layer should use, and the reason it exists: the number a title rounds
    /// its resource sizes to and the granule we actually place on are the **same number from the same place**,
    /// so a pool cannot be built that is finer than the promise without going out of its way to call
    /// [`Resources::new`] with an alignment of its own. Placing finer than the promise is not a conservative
    /// choice: the title writes the size it was told, which runs past a small granule into the next resource.
    pub fn for_title(base: usize, len: usize, watch: usize) -> Resources {
        Self::new(base, len, xg::DEFAULT_RESOURCE_ALIGNMENT as usize, watch)
    }

    /// A pool of `len` bytes at `base`, placing on `place_align` and watched in `watch`-sized pages.
    ///
    /// Prefer [`Resources::for_title`]. This is the general form, and the caller is responsible for the rule
    /// stated there: `place_align` must be at least the alignment the title was promised.
    pub fn new(base: usize, len: usize, place_align: usize, watch: usize) -> Resources {
        debug_assert!(place_align.is_power_of_two() && watch.is_power_of_two());
        debug_assert!(
            watch.is_multiple_of(place_align),
            "the watch page has to be a multiple of what a placement aligns to, or a resource could sit \
             between two watch pages and belong to neither"
        );
        Resources {
            registry: Registry::new(base, len, place_align),
            place_align,
            watch,
            free: vec![(base, len)],
            used: 0,
        }
    }

    /// Take `size` bytes for a resource.
    pub fn reserve(&mut self, size: usize) -> Result<Reservation, Error> {
        let size = size.next_multiple_of(self.place_align);
        let (at, largest) = match self.free.iter().find(|(_, len)| *len >= size) {
            Some((at, _)) => (*at, 0usize),
            // Reported with the largest hole, so the log line says how badly it missed.
            None => (usize::MAX, self.free.iter().map(|(_, len)| *len).max().unwrap_or(0)),
        };
        if at == usize::MAX {
            return Err(Error::OutOfSpace { need: size, largest });
        }
        let id = self
            .registry
            .place(at, size, Kind::Resource)
            .map_err(|r| {
                // Unreachable while the free list is honest, and worth keeping distinct if it ever is not:
                // the allocator and the registry disagreeing is a bug in here, not in the title.
                debug_assert!(false, "the allocator offered {at}+{size} and the registry refused: {r:?}");
                Error::Placed(r)
            })?;
        self.take(at, size);
        self.used += size;
        Ok(Reservation { id, base: at, len: size, first_page: self.page_of(at), pages: self.pages_spanned(at, size) })
    }

    /// Record a **view** over memory that is already placed: it owns nothing, costs nothing in `used`, and
    /// may start anywhere its format allows. It is registered so that the teardown in [`freed_by`] finds it —
    /// a view still pointing at memory the title handed back is the dangling case this whole module is built
    /// around.
    pub fn view(&mut self, base: usize, len: usize) -> Result<u64, Refusal> {
        self.registry.place(base, len, Kind::View)
    }

    /// Give a resource's space back. Returns its length, or `None` for an id that is not ours.
    pub fn release(&mut self, id: u64) -> Option<usize> {
        let gone = self.registry.remove(id)?;
        self.give(gone.base, gone.len);
        self.used -= gone.len;
        Some(gone.len)
    }

    /// Everything standing on `base..base + len`, taken out of the pool.
    ///
    /// This is what a title `Free` or a page hand-back does to us: each id returned is an import to drop and
    /// a set of pages to stop watching. Views go too — a view outliving what it views is the dangling case —
    /// and the caller does not have to ask for them separately.
    pub fn freed_by(&mut self, base: usize, len: usize) -> Vec<u64> {
        let ids = self.registry.covering(base, len);
        for id in &ids {
            // A view coming out returns nothing to the free list — it never took any.
            if let Some(gone) = self.registry.remove(*id) && gone.kind == Kind::Resource {
                self.give(gone.base, gone.len);
                self.used -= gone.len;
            }
        }
        ids
    }

    /// Bytes held by resources right now.
    pub fn used(&self) -> usize {
        self.used
    }

    /// The registry underneath, for a lookup or a covering query that does not change anything.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Which watch page an address falls in.
    fn page_of(&self, at: usize) -> usize {
        (at - self.registry.bounds().0) / self.watch
    }

    /// How many watch pages a resource touches — the number a fault storm is counted in.
    fn pages_spanned(&self, at: usize, size: usize) -> usize {
        let first = self.page_of(at);
        let last = self.page_of(at + size.saturating_sub(1));
        last - first + 1
    }

    /// Carve `size` bytes out of the free run starting at `at`.
    fn take(&mut self, at: usize, size: usize) {
        if let Some(i) = self.free.iter().position(|(start, _)| *start == at) {
            let (_, len) = self.free[i];
            if len == size {
                self.free.remove(i);
            } else {
                self.free[i].0 = at + size;
                self.free[i].1 = len - size;
            }
        }
    }

    /// Return a run, merging with whatever it now touches. Without this, a create/destroy cycle over the same
    /// addresses shatters the pool into fragments too small to use, which is a slow leak with no leak in it.
    fn give(&mut self, at: usize, size: usize) {
        match self.free.iter().position(|(start, _)| *start > at) {
            Some(i) => {
                if self.free[i].0 == at + size {
                    let (_, len) = self.free[i];
                    self.free[i] = (at, size + len);
                } else {
                    self.free.insert(i, (at, size));
                }
            }
            None => self.free.push((at, size)),
        }
        // A run ending exactly where this one begins folds into it. Only the neighbour before can qualify,
        // because the list stays sorted.
        let i = self.free.iter().position(|(start, _)| *start == at).unwrap_or(0);
        if i > 0 && self.free[i - 1].0 + self.free[i - 1].1 == at {
            let (_, len) = self.free.remove(i);
            self.free[i - 1].1 += len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pool as the title sees it: 8 GiB at 0, placements on the alignment slot 25 answers with, watched in
    /// 2 MiB pages.
    fn pool() -> Resources {
        Resources::for_title(0, 8 << 30, 2 << 20)
    }

    #[test]
    fn the_pool_places_on_the_alignment_the_title_was_promised() {
        // The drift this test is against is not arithmetic but coupling: slot 25 answers one number and the
        // pool places on another, which corrupts a texture without an error anywhere. Both sides now read
        // `xg::DEFAULT_RESOURCE_ALIGNMENT`, so this asserts the *behaviour* rather than a repeated literal.
        let mut p = pool();
        let a = p.reserve(1).unwrap();
        let b = p.reserve(1).unwrap();
        assert_eq!(a.len, xg::DEFAULT_RESOURCE_ALIGNMENT as usize);
        assert_eq!(b.base - a.base, xg::DEFAULT_RESOURCE_ALIGNMENT as usize);
        assert!(b.base.is_multiple_of(xg::DEFAULT_RESOURCE_ALIGNMENT as usize));
    }

    #[test]
    fn a_reservation_is_on_the_alignment_we_publish_not_the_one_we_watch() {
        let mut p = pool();
        let a = p.reserve(1000).unwrap();
        assert_eq!(a.base, 0);
        assert_eq!(a.len, 64 << 10, "a 1000-byte resource still occupies a placement granule");
        let b = p.reserve(1000).unwrap();
        assert_eq!(b.base, 64 << 10, "and the next starts 64 KiB along, exactly as slot 25 promises");
        assert_eq!(a.pages, 1);
        assert_eq!(b.pages, 1);
    }

    #[test]
    fn a_resource_straddling_a_huge_page_costs_two_watch_pages() {
        let mut p = pool();
        // Park one resource so the next one is pushed across the 2 MiB line.
        let first = p.reserve(2 << 20).unwrap();
        assert_eq!((first.first_page, first.pages), (0, 1));
        let second = p.reserve(64 << 10).unwrap();
        assert_eq!(second.base, 2 << 20);
        let straddle = p.reserve((2 << 20) - (64 << 10) + 1).unwrap();
        assert_eq!(straddle.first_page, 1);
        assert_eq!(
            straddle.pages, 2,
            "it starts inside page 1 and ends inside page 2, so watching it faults twice"
        );
    }

    #[test]
    fn released_space_is_reused_rather_than_fragmented() {
        let mut p = pool();
        let a = p.reserve(2 << 20).unwrap();
        let b = p.reserve(2 << 20).unwrap();
        let c = p.reserve(2 << 20).unwrap();
        assert_eq!(p.used(), 6 << 20);
        // Free the middle one, then the two around it: without merging, the pool is left with a 2 MiB island
        // and two edges, and a 6 MiB request fails despite 8 MiB having been handed back.
        assert_eq!(p.release(b.id), Some(2 << 20));
        assert_eq!(p.release(a.id), Some(2 << 20));
        assert_eq!(p.release(c.id), Some(2 << 20));
        assert_eq!(p.used(), 0);
        let big = p.reserve(6 << 20).unwrap();
        assert_eq!(big.base, 0);
        assert_eq!(p.used(), 6 << 20);
    }

    #[test]
    fn an_impossible_request_says_by_how_much_it_missed() {
        let mut p = Resources::new(0, 4 << 20, 64 << 10, 2 << 20);
        let all = p.reserve(4 << 20).unwrap();
        assert_eq!(p.reserve(64 << 10), Err(Error::OutOfSpace { need: 64 << 10, largest: 0 }));
        assert_eq!(p.release(all.id), Some(4 << 20));

        // Four 1 MiB resources fill a 4 MiB pool; releasing the second leaves a 1 MiB hole with live
        // neighbours on both sides, so nothing merges and a 2 MiB request has to report *that* number rather
        // than a bare "out of memory". The first version of this line expected 1 MiB from a different
        // arrangement and got 2 MiB: the allocator was merging the released run with the untouched remainder
        // of the pool, which is correct, and the test was the thing that was wrong.
        let mut q = Resources::new(0, 4 << 20, 64 << 10, 2 << 20);
        let _a = q.reserve(1 << 20).unwrap();
        let b = q.reserve(1 << 20).unwrap();
        let _c = q.reserve(1 << 20).unwrap();
        let _d = q.reserve(1 << 20).unwrap();
        q.release(b.id).unwrap();
        assert_eq!(q.reserve(2 << 20), Err(Error::OutOfSpace { need: 2 << 20, largest: 1 << 20 }));
        // And the hole is real, not a lost run: something that fits takes it.
        assert_eq!(q.reserve(1 << 20).map(|r| r.base), Ok(1 << 20));
    }

    #[test]
    fn freeing_a_range_takes_everything_standing_on_it() {
        let mut p = pool();
        let a = p.reserve(4 << 20).unwrap();
        let b = p.reserve(4 << 20).unwrap();
        // A view over part of `b`, which owns nothing and so is not counted in `used`, but must still go when
        // the memory under it does.
        let v = p.view(b.base, 1 << 20).unwrap();
        let gone = p.freed_by(2 << 20, 2 << 20);
        assert_eq!(gone, vec![a.id], "only what touches 2 MiB..4 MiB");
        assert_eq!(p.used(), 4 << 20, "and the accounting follows");
        assert!(p.registry().lookup(a.base).is_none());
        assert!(
            p.registry().covering(b.base, 1 << 20).contains(&v),
            "the untouched resource and its view are still there"
        );
        // The freed space is usable again, which is the whole point of the teardown being a reclaim.
        let again = p.reserve(2 << 20).unwrap();
        assert_eq!(again.base, 0);
    }

    #[test]
    fn an_unknown_id_is_not_a_panic_and_not_a_reclaim() {
        let mut p = pool();
        assert_eq!(p.release(4242), None);
        assert_eq!(p.freed_by(1 << 30, 1 << 20), Vec::<u64>::new());
        assert_eq!(p.used(), 0);
    }
}
