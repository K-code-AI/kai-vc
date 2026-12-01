//! The pool as the memory the title's `xmem` calls are served from.
//!
//! [`crate::exports::Backing`] exists so `xmem` can do its accounting without knowing where the
//! memory comes from. This is the answer for our design: one mapping, `crates/pool`'s, at the
//! addresses the title expects, backed by huge pages and imported by host pointer.

use pool::{MapHint, Pool};
use xmem::exports::Backing;
use xmem::HUGE;

/// A free range, in bytes from the start of the pool.
#[derive(Debug, Clone, Copy)]
struct Free {
    at: usize,
    len: usize,
}

/// Bump-allocate with reuse, over one pool.
///
/// First-fit over a sorted, coalesced free list rather than a general allocator: every request is a
/// multiple of 2 MB, every address the title sees has to stay put once the card has been given it,
/// and a general allocator would be a thing to audit rather than a thing to reason about. The
/// alignment argument is honoured because the title asks for 2 MB and 64 KB forms; anything larger
/// than the pool's own granularity rounds up to a huge page, since a 4 KB island in this mapping is
/// the fault storm the pool exists to prevent.
pub struct PoolBacking {
    pool: Pool,
    /// Bytes from the pool's start handed out or reserved by the cursor.
    cursor: usize,
    free: Vec<Free>,
}

impl PoolBacking {
    /// Map a pool of `bytes` and serve allocations from it.
    pub fn map(bytes: usize) -> std::io::Result<PoolBacking> {
        Ok(PoolBacking::over(Pool::map(bytes, MapHint::default())?))
    }

    /// Serve allocations from a pool the loader already mapped, at the address the title expects.
    pub fn over(pool: Pool) -> PoolBacking {
        PoolBacking {
            pool,
            cursor: 0,
            free: Vec::new(),
        }
    }

    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// Bytes in use by the title, counted as everything the cursor has passed minus what is free.
    pub fn handed_out(&self) -> usize {
        self.cursor - self.free.iter().map(|f| f.len).sum::<usize>()
    }

    /// Where a range of `size` would land inside `block`, aligned in the address space rather than
    /// relative to the pool. The distinction is not academic: the pool's own base is 2 MB aligned,
    /// which is all it promises, so a request for 4 MB alignment aligned *relative to the pool*
    /// comes back misaligned in the only space the title addresses.
    fn place(&self, at: usize, align: usize) -> usize {
        // Parenthesised, and worth the comment: `-` binds tighter than `&` in Rust, so without them
        // this subtracts the base from the mask instead of from the rounded address, and produces an
        // offset large enough to walk the cursor off the end of the pool.
        ((self.pool.addr() + at + align - 1) & !(align - 1)) - self.pool.addr()
    }

    fn fits(&self, block: &Free, size: usize, align: usize) -> bool {
        let start = self.place(block.at, align);
        // The alignment may waste up to `align - 1` bytes at the front of the block.
        start - block.at + size <= block.len
    }

    fn take(&mut self, index: usize, size: usize, align: usize) -> usize {
        let block = self.free[index];
        let start = self.place(block.at, align);
        let waste = start - block.at;
        let after = block.at + block.len - (start + size);
        // Replace one block with whatever is left of it at either side. Zero-length pieces are not
        // kept: a free list of empty ranges is a free list that lies about fragmentation.
        let mut pieces: Vec<Free> = Vec::new();
        if waste > 0 {
            pieces.push(Free {
                at: block.at,
                len: waste,
            });
        }
        if after > 0 {
            pieces.push(Free {
                at: start + size,
                len: after,
            });
        }
        self.free.remove(index);
        self.free.extend(pieces);
        self.free.sort_by_key(|f| f.at);
        start
    }
}

impl Backing for PoolBacking {
    fn reserve(&mut self, size: usize, align: usize) -> Option<usize> {
        if size == 0 || !size.is_multiple_of(HUGE) {
            // `xmem` rounds every request up before it gets here; anything else is a caller that
            // skipped that step, and handing out an unaligned range would be worse than refusing.
            return None;
        }
        let align = align.max(HUGE);
        for index in 0..self.free.len() {
            if self.fits(&self.free[index], size, align) {
                return Some(self.pool.addr() + self.take(index, size, align));
            }
        }
        // The frontier needs the same alignment as the free list. Missing this hands back an address
        // that is a huge page past an unaligned point, which is precisely what the pool exists to
        // avoid: the title's 2 MB pages would straddle two of ours, and every write watch over the
        // range would have to be re-armed at 4 KB granularity.
        let at = self.place(self.cursor, align);
        if at + size > self.pool.len() {
            return None;
        }
        self.cursor = at + size;
        Some(self.pool.addr() + at)
    }

    fn release(&mut self, address: usize, size: usize) -> bool {
        let base = self.pool.addr();
        if size == 0 || !size.is_multiple_of(HUGE) {
            return false;
        }
        let Some(at) = address.checked_sub(base) else {
            return false;
        };
        if !at.is_multiple_of(HUGE) || at + size > self.pool.len() {
            return false;
        }
        // Coalesce with whichever neighbours this touches. Without this, a title that allocates and
        // frees in a steady rhythm fragments the pool until it cannot serve a large request, which
        // is a failure that appears minutes into a session and looks like exhaustion.
        let mut merged = Free { at, len: size };
        let mut keep: Vec<Free> = Vec::with_capacity(self.free.len() + 1);
        for block in self.free.drain(..) {
            if block.at + block.len == merged.at {
                merged.at = block.at;
                merged.len += block.len;
            } else if merged.at + merged.len == block.at {
                merged.len += block.len;
            } else {
                keep.push(block);
            }
        }
        keep.push(merged);
        keep.sort_by_key(|f| f.at);
        self.free = keep;
        true
    }

    /// Not wired, and said so rather than pretended.
    ///
    /// The title's physical-page calls name frames that get mapped onto addresses it chose. That
    /// needs frames held separately from the mapping and moved with `mremap` - the mechanism the
    /// NVIDIA layer exists to build - and until it is built the honest answer to the title is FALSE,
    /// which is an answer it already handles. Returning a plausible handle here would have the title
    /// reading memory that is not the frame it asked for.
    fn allocate_pages(&mut self, _count: &mut usize, _slots: &mut [usize]) -> bool {
        false
    }

    fn free_pages(&mut self, _pages: &[usize]) -> bool {
        false
    }

    fn map_at(&mut self, _address: usize, _pages: &[usize]) -> Option<usize> {
        None
    }

    fn map_scatter(&mut self, _addresses: &[usize], _pages: &[usize]) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xmem::{Ledger, exports};

    fn backing(pages: usize) -> PoolBacking {
        PoolBacking::map(pages * HUGE).expect("map")
    }

    #[test]
    fn an_allocation_lands_inside_the_pool_and_on_a_huge_boundary() {
        let mut b = backing(8);
        let at = b.reserve(2 * HUGE, HUGE).expect("room");
        assert_eq!(at % HUGE, 0);
        assert!(at >= b.pool().addr() && at + 2 * HUGE <= b.pool().addr() + b.pool().len());
    }

    #[test]
    fn two_allocations_do_not_overlap() {
        let mut b = backing(8);
        let a = b.reserve(HUGE, HUGE).expect("first");
        let c = b.reserve(3 * HUGE, HUGE). expect("second");
        assert!(c >= a + HUGE, "the second starts after the first ends");
        assert_eq!(b.handed_out(), 4 * HUGE);
    }

    #[test]
    fn a_freed_block_is_reused_instead_of_growing_the_pool() {
        let mut b = backing(4);
        let a = b.reserve(HUGE, HUGE).expect("first");
        let keep = b.reserve(HUGE, HUGE).expect("second");
        assert!(b.release(a, HUGE));
        let again = b.reserve(HUGE, HUGE).expect("reused");
        assert_eq!(again, a, "first-fit takes the hole back");
        assert_ne!(keep, again);
        assert_eq!(b.handed_out(), 2 * HUGE, "and the pool did not grow");
    }

    #[test]
    fn freeing_neighbours_merges_so_a_large_request_still_fits() {
        // The failure this prevents is the slow one: a title that allocates and frees in rhythm
        // fragments a pool that has plenty of bytes in it, and a large allocation starts failing
        // while the ledger says there is room.
        // Exactly full, so the frontier cannot quietly satisfy the request and the test is really
        // about the holes.
        let mut b = backing(3);
        let a = b.reserve(HUGE, HUGE).expect("a");
        let m = b.reserve(HUGE, HUGE).expect("m");
        let c = b.reserve(HUGE, HUGE).expect("c");
        assert!(b.release(a, HUGE));
        assert!(b.release(c, HUGE));
        assert_eq!(b.free.len(), 2, "two holes, not one");
        assert!(b.reserve(3 * HUGE, HUGE).is_none(), "three in a row do not fit yet");
        assert!(b.release(m, HUGE));
        assert_eq!(b.free.len(), 1, "the middle joins them");
        assert!(b.reserve(3 * HUGE, HUGE).is_some(), "and now they serve it");
    }

    #[test]
    fn a_request_larger_than_the_pool_is_refused() {
        let mut b = backing(2);
        assert_eq!(b.reserve(4 * HUGE, HUGE), None);
        assert_eq!(b.handed_out(), 0);
    }

    #[test]
    fn a_release_outside_the_pool_is_refused_rather_than_trusted() {
        let mut b = backing(4);
        let at = b.reserve(HUGE, HUGE).expect("room");
        assert!(!b.release(at - HUGE, HUGE), "below the pool");
        assert!(!b.release(at + 4 * HUGE, HUGE), "past the end");
        assert!(!b.release(at + 4096, HUGE), "not on a boundary");
        assert!(!b.release(at, 0), "nothing to give back");
    }

    #[test]
    fn alignment_larger_than_a_huge_page_is_honoured() {
        let mut b = backing(8);
        let a = b.reserve(HUGE, HUGE).expect("first");
        let at = b.reserve(HUGE, 4 * HUGE).expect("aligned");
        assert_eq!(at % (4 * HUGE), 0, "the title's alignment, not ours");
        assert_ne!(at, a);
    }

    #[test]
    fn the_title_allocates_and_frees_through_the_real_entry_points() {
        // The point of the crate split, checked end to end: the title's call, the ledger, the pool.
        let ledger = Ledger::new(64 << 30, 8 << 30);
        assert!(exports::install(ledger, Box::new(backing(8))));
        let p = exports::XMemAllocDefault(3 * HUGE, 0);
        assert!(!p.is_null(), "a real pool answers with a real address");
        assert_eq!(p as usize % HUGE, 0);
        let mut stats = xmem::WorkingSet::default();
        // SAFETY: our own structure, and the export checks the pointer anyway.
        assert_eq!(unsafe { exports::XMemGetWorkingSetStatistics(0, &mut stats) }, 1);
        assert_eq!(stats.title_used, 3 * HUGE, "charged, and already on a boundary");
        exports::XMemFreeDefault(p, 0);
        // SAFETY: as above.
        assert_eq!(unsafe { exports::XMemGetWorkingSetStatistics(0, &mut stats) }, 1);
        assert_eq!(stats.title_used, 0, "and given back");
        // A request that is not on a boundary rounds up, so the ledger charges what was mapped.
        let p = exports::XMemAllocDefault(HUGE + 1, 0);
        assert!(!p.is_null());
        // SAFETY: our own structure.
        assert_eq!(unsafe { exports::XMemGetWorkingSetStatistics(0, &mut stats) }, 1);
        assert_eq!(stats.title_used, 2 * HUGE, "one byte asked for, one page charged");
    }

    #[test]
    fn the_physical_page_calls_say_no_until_frames_can_be_moved() {
        let mut b = backing(4);
        let mut count = 4;
        let mut slots = [0usize; 4];
        assert!(!b.allocate_pages(&mut count, &mut slots));
        assert!(!b.free_pages(&[1, 2]));
        assert_eq!(b.map_at(b.pool().addr(), &[1]), None);
        assert!(!b.map_scatter(&[b.pool().addr()], &[1]));
    }
}
