//! What sits where inside one import.
//!
//! [`Pool`](crate::Pool) is a range of host addresses the card may read. It does not say what the
//! title put there, and almost every title-facing slot needs that: `CreateResourceAtAddress` has to refuse
//! a resource that runs off the end of the pool, a view has to be told which resource it is a view *of*,
//! and — the one that decides whether the pool can be trusted at all — when the title frees a range we
//! have to know which resources were standing on those pages so their imports can be dropped. A stale
//! import over memory the title handed back is not a leak; it is the card reading someone else's bytes.
//!
//! Two kinds, because the title's own usage makes the distinction real. A [`Kind::Resource`] owns its
//! pages: two of them overlapping would mean one overwriting the other. A [`Kind::View`] does not: the
//! reference notes a 174 MiB heap whose first 27 MiB are read-only sampled and the remaining 147 MiB
//! writable, which is a shader-visible view and a UAV looking at **different parts of one allocation** at
//! the same time. Rejecting that is correct-looking and fatal; counting a view's bytes as though it owned
//! them would report a budget twice used. So overlap is refused for one kind and expected of the other,
//! and the byte total counts only the first.
//!
//! Addresses here are the pool's own coordinates — the same numbers the title uses, since the pool is
//! mapped where the title's memory is. Nothing in this module touches Vulkan, so all of it is testable
//! without a card, which is the point of keeping the bookkeeping in [`pool`](crate) rather than in
//! the `gpu` crate next door.

use std::collections::BTreeMap;

/// Whether a placement owns its pages or merely looks at them.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Backed by memory: nothing else of this kind may share its range.
    Resource,
    /// A window onto a resource, which may cover any part of it and may overlap other views freely.
    View,
}

/// One accepted placement.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    /// Ours, not the title's: stable across removals, and never zero so it can serve as a handle.
    pub id: u64,
    pub base: usize,
    pub len: usize,
    pub kind: Kind,
}

/// Why a placement was refused, phrased so the caller can answer the title in the right tone.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A zero-length resource is what a caller passes when it decoded the description wrong, and it would
    /// otherwise sit at any address and match every query.
    ZeroLength,
    /// A **resource** not starting on the pool's granularity. The pool is 2 MB pages and the watch over
    /// it is priced per page, so a resource between pages makes one page belong to two owners. Views
    /// are never refused for this: they own no pages.
    Unaligned,
    /// Partly or wholly outside the pool.
    Outside,
    /// `base + len` wrapped. Reported as itself because "outside" would be a lie about a caller that
    /// passed a size the pool could never hold, and those are different bugs to chase.
    Overflow,
    /// A resource is already standing on these pages; the id is which one.
    Occupied(u64),
}

/// The set of placements inside one [`Pool`](crate::Pool).
#[derive(Debug)]
pub struct Registry {
    base: usize,
    len: usize,
    align: usize,
    next_id: u64,
    /// Insertion order is kept: the title's own order of creation is what makes a log readable, and the
    /// lists are short — thousands, not millions — so a scan beats the bookkeeping of a tree.
    placed: Vec<Placed>,
    /// resource base -> index into `placed`, for the lookup a view does on every call.
    by_base: BTreeMap<usize, usize>,
}

impl Registry {
    /// A registry for the pool at `base..base + len`, whose resources must start on a multiple of `align`.
    /// `align` is the pool's page granularity, not the card's import alignment: the two are both 2 MB in
    /// practice and the reason to state it is that a resource between pages has two owners.
    pub fn new(base: usize, len: usize, align: usize) -> Registry {
        debug_assert!(align.is_power_of_two(), "granularity is a page, not an arbitrary number");
        Registry { base, len, align, next_id: 1, placed: Vec::new(), by_base: BTreeMap::new() }
    }

    /// The pool's own extent, so a caller can print what it is validating against.
    pub fn bounds(&self) -> (usize, usize) {
        (self.base, self.len)
    }

    /// Accept or refuse one placement.
    pub fn place(&mut self, base: usize, len: usize, kind: Kind) -> Result<u64, Refusal> {
        if len == 0 {
            return Err(Refusal::ZeroLength);
        }
        // Checked first, before any comparison: an extent that wraps would otherwise read as a small range
        // at a huge address, and a huge address is inside no pool, so it would be refused for the wrong
        // reason and the wrong reason is what gets filed as a title bug.
        let end = match base.checked_add(len) {
            Some(end) => end,
            None => return Err(Refusal::Overflow),
        };
        if base < self.base || end > self.base + self.len {
            return Err(Refusal::Outside);
        }
        if kind == Kind::Resource {
            // The granularity is a rule about *owning* pages: a resource that starts between two 2 MB pages
            // gives one page to two owners, and the watch over the pool prices a fault per page. A view owns
            // nothing, so it may start wherever its format allows — which matters, because the reference's
            // own 174 MiB heap splits at 27 MiB, and a layer that demanded page alignment of a view would
            // refuse the title's first UAV.
            if !(base - self.base).is_multiple_of(self.align) {
                return Err(Refusal::Unaligned);
            }
            if let Some(clash) =
                self.placed.iter().find(|p| p.kind == Kind::Resource && overlaps(base, end, p))
            {
                return Err(Refusal::Occupied(clash.id));
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        // Only resources are indexed by address, and the first test written caught why: a view placed at
        // the base of its own resource — the ordinary case for a shader-visible view of a whole heap —
        // otherwise replaces the resource in the map, and the one question the map exists to answer starts
        // returning the wrong owner. Views are found by `covering`, which is what asks about them.
        if kind == Kind::Resource {
            self.by_base.insert(base, self.placed.len());
        }
        self.placed.push(Placed { id, base, len, kind });
        Ok(id)
    }

    /// Take a placement out, which is what a freed resource's import being dropped follows.
    pub fn remove(&mut self, id: u64) -> Option<Placed> {
        let at = self.placed.iter().position(|p| p.id == id)?;
        let gone = self.placed.remove(at);
        // The index moved everything after it, and a map of stale indices is worse than no map. Rebuild:
        // this runs on frees, not per draw, and the lists are thousands long.
        self.by_base.clear();
        for (i, p) in self.placed.iter().enumerate() {
            self.by_base.insert(p.base, i);
        }
        Some(gone)
    }

    /// The **resource** that starts exactly here, which is the question a view asks when it is handed an
    /// address and must say what it is looking at. Views are deliberately not in this index: several of
    /// them share a base with their resource and with each other, and an index that answers with one of
    /// them at random is worse than no index. Ask [`covering`](Self::covering) about views.
    pub fn lookup(&self, base: usize) -> Option<&Placed> {
        self.by_base.get(&base).map(|i| &self.placed[*i])
    }

    /// Every placement touching `base..base + len`, in creation order.
    ///
    /// This is the teardown question: the title freed a range, and each answer is an import to drop and a
    /// set of pages to stop watching. It returns views as well as resources on purpose — a view outliving
    /// what it views is exactly the dangling case, and the caller can filter by [`Kind`] if it wants one
    /// or the other.
    pub fn covering(&self, base: usize, len: usize) -> Vec<u64> {
        let Some(end) = base.checked_add(len) else {
            return Vec::new();
        };
        self.placed.iter().filter(|p| overlaps(base, end, p)).map(|p| p.id).collect()
    }

    /// Bytes the title's resources occupy. Views are excluded because they alias: adding their lengths
    /// would report a pool used twice over, and a budget that lies about usage is how a cache evicts
    /// something it should have kept.
    pub fn bytes_owned(&self) -> usize {
        self.placed.iter().filter(|p| p.kind == Kind::Resource).map(|p| p.len).sum()
    }

    /// How many placements of either kind are recorded.
    pub fn count(&self) -> usize {
        self.placed.len()
    }
}

/// Half-open overlap, with `end` already computed so the arithmetic is done once and checked once.
fn overlaps(base: usize, end: usize, p: &Placed) -> bool {
    base < p.base + p.len && p.base < end
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pool in the title's shape: 8 GiB at address 0, 2 MB pages.
    fn pool() -> Registry {
        Registry::new(0, 8 << 30, 2 << 20)
    }

    #[test]
    fn a_resource_inside_the_pool_is_accepted_and_numbered() {
        let mut r = pool();
        assert_eq!(r.place(0, 2 << 20, Kind::Resource), Ok(1));
        assert_eq!(r.place(4 << 20, 6 << 20, Kind::Resource), Ok(2));
        assert_eq!(r.count(), 2);
        assert_eq!(r.bytes_owned(), 8 << 20);
    }

    #[test]
    fn a_wrapping_extent_is_refused_as_itself_and_not_as_being_outside() {
        let mut r = pool();
        // The bug this guards is the quiet one: `base + len` wrapping to a small number makes the range
        // look like it fits anywhere, and "outside the pool" sends whoever reads the log looking for an
        // address bug when the real fault is a size nobody could allocate.
        assert_eq!(r.place(usize::MAX - 8, 16, Kind::Resource), Err(Refusal::Overflow));
        assert_eq!(r.place(usize::MAX / 2, usize::MAX, Kind::Resource), Err(Refusal::Overflow));
        assert_eq!(r.count(), 0, "a refused placement leaves nothing behind");
    }

    #[test]
    fn a_range_straddling_the_end_of_the_pool_is_refused() {
        let mut r = pool();
        let last = 8usize << 30;
        assert_eq!(r.place(last - (2 << 20), 2 << 20, Kind::Resource), Ok(1), "the last page fits");
        assert_eq!(r.place(last - (1 << 20), 2 << 20, Kind::Resource), Err(Refusal::Outside));
        assert_eq!(r.place(last, 2 << 20, Kind::Resource), Err(Refusal::Outside), "one past the end");
    }

    #[test]
    fn a_resource_between_pages_has_two_owners_and_is_refused() {
        let mut r = pool();
        assert_eq!(r.place(1 << 20, 2 << 20, Kind::Resource), Err(Refusal::Unaligned));
        // And a pool whose granularity is smaller accepts what the 2 MB one would not: the rule is the
        // granularity, not an arbitrary preference for round numbers.
        let mut fine = Registry::new(0, 8 << 30, 64 << 10);
        assert_eq!(fine.place(1 << 20, 64 << 10, Kind::Resource), Ok(1));
    }

    #[test]
    fn two_resources_never_share_pages_and_a_view_may_alias_one() {
        let mut r = pool();
        let heap = r.place(0, 174 << 20, Kind::Resource).unwrap();
        // The reference's own shape: one heap, a read-only prefix and a writable remainder, which is two
        // views over parts of one allocation. A layer that treated these as resources would refuse the
        // title's first frame.
        assert_eq!(r.place(0, 27 << 20, Kind::View), Ok(2));
        assert_eq!(r.place(27 << 20, 147 << 20, Kind::View), Ok(3));
        assert_eq!(r.lookup(0).map(|p| p.id), Some(heap));
        assert_eq!(
            r.place(0, 1 << 20, Kind::Resource),
            Err(Refusal::Occupied(heap)),
            "but a second resource on the same pages is refused, and says which one is in the way"
        );
        assert_eq!(
            r.bytes_owned(),
            174 << 20,
            "the two views add nothing to what the pool is actually holding"
        );
    }

    #[test]
    fn covering_finds_everything_whose_pages_are_going_and_nothing_whose_are_not() {
        let mut r = pool();
        let a = r.place(0, 4 << 20, Kind::Resource).unwrap();
        let b = r.place(4 << 20, 4 << 20, Kind::Resource).unwrap();
        let c = r.place(10 << 20, 2 << 20, Kind::Resource).unwrap();
        // Freeing the middle of `a` through the start of `b`: both answers are right and neither alone is
        // enough. A teardown that only looked for a placement *starting* in the range would leave `a`'s
        // import alive over memory the title owns again.
        assert_eq!(r.covering(2 << 20, 4 << 20), vec![a, b]);
        assert_eq!(r.covering(8 << 20, 2 << 20), Vec::<u64>::new(), "the hole between b and c is nobody's");
        assert_eq!(r.covering(11 << 20, 1 << 20), vec![c], "a range wholly inside one resource finds it");
        assert_eq!(r.covering(0, 12 << 20), vec![a, b, c], "and a wide range finds all of them");
        assert_eq!(r.covering(0, 0), Vec::<u64>::new(), "an empty query asks about no pages");
    }

    #[test]
    fn a_removed_resource_frees_its_space_and_the_lookup_stays_honest() {
        let mut r = pool();
        let a = r.place(0, 2 << 20, Kind::Resource).unwrap();
        let b = r.place(2 << 20, 2 << 20, Kind::Resource).unwrap();
        assert_eq!(r.remove(a).map(|p| p.id), Some(a));
        assert_eq!(r.lookup(0), None, "and nothing is found where it was");
        assert_eq!(r.place(0, 2 << 20, Kind::Resource), Ok(3), "the space is usable again");
        // The index into `placed` shifted when `a` came out; a stale map would answer with `b` for the
        // address `b` never had.
        assert_eq!(r.lookup(2 << 20).map(|p| p.id), Some(b));
        assert_eq!(r.remove(999), None, "an unknown id is not a panic");
    }
}
