//! What `xmem.dll` owes the title, and the accounting behind it.
//!
//! The title imports twelve functions from a module that does not exist on Linux. That module is
//! this project's subject: it is where a Series title says how much memory it wants, where it says
//! memory is going to the card, and where it asks how full it is. Our pool, our watch and our
//! residency model are all upstream of these twelve calls and none of them has a caller until this
//! exists.
//!
//! The signatures are not guesses. `Valhalla-xmem` and `foxhound` both implement this module and
//! run the same title, so the shapes came from code that works; `docs/knowledge.md` records which
//! ones are verified and which are inferred.
//!
//! # The one field that decides how the game looks
//!
//! `XMemGetWorkingSetStatistics` is not diagnostics. A title budgets its streaming, its texture
//! mip levels and its level-of-detail switches from what it is told here, so a layer that answers
//! carelessly changes the game's visual choices before a single frame is drawn. The failure mode is
//! documented in the inspiration line and worth stating plainly: when the answer reports the
//! *layer's own process* commit, a title sees itself using 27 GB against a limit of 13.5 and
//! concludes it is far over budget - which shows up as distant detail that never arrives, and gets
//! debugged as a rendering bug.
//!
//! The figures on the other side of that honesty are the console's. The title is told 7,776 MiB of
//! title memory and no GPU-optimal tier, which is what a Series S says; the earlier default of 13.5 GB
//! plus a 6 GB card tier was two and a half times a Series S's budget, and a title that believes it has
//! that streams more, keeps higher mips and pushes detail further — a visual change bought with an
//! accounting convenience. What we can back is a different question with a different answer (128 GB),
//! and the pool answers it; the reported number is the parity surface, not the capacity.
//!
//! So this crate keeps its own ledger and answers from it. The title's use is what the title
//! allocated through us, nothing else: not our heap, not the card's pages, not the pool's slack.
//! And the two `gpu_optimal` fields, which on console are the fast memory class, are where **our
//! card tier** goes: the title then sees a console-shaped picture, and its own streaming decisions
//! become feedback for our residency instead of noise.
//!
//! # What is not here
//!
//! No `#[no_mangle] extern "system"` entry points. Those belong to the DLL that wraps this, which
//! also needs the Windows target and the HLE module plumbing; keeping the arithmetic on this side
//! means it is tested on Linux, where it can be run a thousand times, rather than only inside a
//! running title.

use std::fmt;

/// 2 MiB. Physical pages in this API are huge pages, which is the same requirement the pool and the
/// write-watch already have, arriving as an API rule rather than a performance note.
pub mod exports;

// The Windows half of the same crate: a backing that asks the operating system for memory and the
// `DllMain` that installs it. Nothing in the Linux build sees it.
#[cfg(all(windows, feature = "dll"))]
mod windows;

pub const HUGE: usize = 2 << 20;

/// The structure the title reads, in the oldest layout we know of. Newer titles pass other values
/// in `which` and read the same leading fields, so this is the one to match.
///
/// The field order *is* the ABI. `layout_matches_what_the_title_reads` below pins every offset,
/// because a reordered field is a wrong number the title acts on with no symptom at the call.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WorkingSet {
    /// What the title may allocate, after any memory it has handed back to the system.
    pub title_limit: usize,
    /// What the title has allocated through us. **Not** this process's commit.
    pub title_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub physical_pages: u32,
    /// The fast class on console; here, the room we give the card tier.
    pub gpu_optimal_limit: usize,
    /// What our residency has actually placed on the card.
    pub gpu_optimal_used: usize,
    pub tools_gpu_optimal_limit: usize,
    pub tools_gpu_optimal_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
}

/// A title's memory, counted as the title would count it.
///
/// Every number in here is the title's own. The layer's costs are deliberately absent, and the
/// module comment says why: the title acts on these figures.
#[derive(Debug, Clone)]
pub struct Ledger {
    /// What we are willing to give the title in the first place.
    title_room: usize,
    /// Memory the title has given back to the system through `XMemTransferMemory`, which lowers the
    /// limit it is told rather than raising our available RAM: on console the transfer moves the
    /// boundary, and a title that transferred 4 GB expects to be told it has 4 GB less.
    transferred: usize,
    used: usize,
    stack_used: u64,
    gpu_limit: usize,
    gpu_used: usize,
    kernel_used: u64,
    kernel_limit: u64,
}

/// What Windows reports about one range of the address space, declared here rather than only on
/// Windows because the arithmetic over it is worth testing where tests can run.
///
/// **The layout was measured, not remembered.** A first version put `State`, `Protect` and `Type` on
/// 8-byte offsets and came to 56 bytes; `offset_of!` assertions passed, because they describe this
/// struct and not the ABI, and the real `VirtualQueryEx` returned 48 and was read as a failure. On
/// x64 those three are consecutive 4-byte fields and the structure is **48 bytes**. The check that
/// caught it is in the commit: `crates/xmem --example xmem_probe` under Wine, and a nine-line C
/// program that prints what the call actually returns. An assertion that agrees with itself is not
/// evidence.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemoryBasicInformation {
    pub base_address: *mut core::ffi::c_void,
    pub allocation_base: *mut core::ffi::c_void,
    pub allocation_protect: u32,
    _pad0: u32,
    pub region_size: usize,
    pub state: u32,
    pub protect: u32,
    pub kind: u32,
    _pad1: u32,
}

/// The console's answer: the host's information, then the XMem flags and tag.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BasicInformation {
    pub host: MemoryBasicInformation,
    /// The memory class. `GRAPHICS` for anything committed.
    pub flags: u64,
    pub tag_code: u32,
    pub tag: [u8; 4],
}

/// `MEM_COMMIT`.
pub const MEM_COMMIT: u32 = 0x0000_1000;
/// `PAGE_READWRITE`.
pub const PAGE_READWRITE: u32 = 0x04;
/// `MEM_PRIVATE`.
pub const MEM_PRIVATE: u32 = 0x0002_0000;
/// The console's flag for the graphics class.
///
/// Every committed page reports it, which is a shortcut and is written down as one: in this layer the
/// title's memory is GPU-reachable, so it is not a lie, and the one caller in this title — the BVH
/// builder shipped beside the exe — asks precisely because it wants graphics memory. A title that
/// told CPU-only memory apart would need the flags of each region remembered instead.
pub const GRAPHICS: u64 = 3;

// Offsets read off the x64 layout and confirmed against what `VirtualQueryEx` fills — see above.
const _: () = assert!(core::mem::size_of::<MemoryBasicInformation>() == 48);
const _: () = assert!(core::mem::offset_of!(MemoryBasicInformation, region_size) == 0x18);
const _: () = assert!(core::mem::offset_of!(MemoryBasicInformation, state) == 0x20);
const _: () = assert!(core::mem::offset_of!(MemoryBasicInformation, protect) == 0x24);
const _: () = assert!(core::mem::offset_of!(MemoryBasicInformation, kind) == 0x28);
const _: () = assert!(core::mem::size_of::<BasicInformation>() == 64);

/// The answer for `address`, from the host's report and from what we handed out.
///
/// `None` when neither can speak for it. That matters more than it looks: a caller sizes a buffer
/// from `region_size`, so inventing an extent is worse than refusing, and a query that says "free"
/// with a made-up run length has caused a buffer overflow nobody can trace back to it.
pub fn basic_information(
    host: Option<MemoryBasicInformation>,
    ours: Option<(usize, usize)>,
) -> Option<BasicInformation> {
    let filled = |host: MemoryBasicInformation| BasicInformation {
        host,
        flags: if host.state & MEM_COMMIT != 0 { GRAPHICS } else { 0 },
        tag_code: 0,
        tag: [0; 4],
    };
    if let Some(host) = host.filter(|h| h.state & MEM_COMMIT != 0) {
        return Some(filled(host));
    }
    // Ours and the host did not say committed: it is ours, so it is committed, and the extent we
    // handed out is the truth about it even where the host's answer is thin.
    if let Some((base, size)) = ours {
        let host = MemoryBasicInformation {
            base_address: base as *mut core::ffi::c_void,
            allocation_base: base as *mut core::ffi::c_void,
            allocation_protect: PAGE_READWRITE,
            _pad0: 0,
            region_size: size,
            state: MEM_COMMIT,
            protect: PAGE_READWRITE,
            kind: MEM_PRIVATE,
        _pad1: 0,
};
        return Some(filled(host));
    }
    // A region the host reports free is worth relaying — a free run is an answer, not a failure —
    // but only with the extent the host actually gave.
    host.filter(|h| h.region_size > 0).map(filled)
}

impl Ledger {
    /// A ledger for a title with `title_room` of addressable memory and `gpu_room` of card tier.
    pub fn new(title_room: usize, gpu_room: usize) -> Ledger {
        Ledger {
            title_room,
            transferred: 0,
            used: 0,
            stack_used: 0,
            gpu_limit: gpu_room,
            gpu_used: 0,
            kernel_used: 0,
            kernel_limit: 0,
        }
    }

    /// The limit the title is told: our room, less what it handed to the system.
    pub fn title_limit(&self) -> usize {
        self.title_room.saturating_sub(self.transferred)
    }

    pub fn title_used(&self) -> usize {
        self.used
    }

    /// Reserve `bytes` for the title. False when the title is over the limit it was just told,
    /// which is the honest answer and the one a console gives: the title has its own fallback for
    /// an allocation that fails, and letting it exceed the number we reported makes that code dead
    /// and our own memory behaviour unexplainable.
    pub fn allocate(&mut self, bytes: usize) -> bool {
        let next = self.used.saturating_add(bytes);
        if next > self.title_limit() {
            return false;
        }
        self.used = next;
        true
    }

    /// Release `bytes`. A title that frees more than it allocated is a bug in the title, but the
    /// ledger clamps rather than wrapping: a wrapped `title_used` reads as an enormous allocation
    /// to every later budget decision the title makes.
    pub fn free(&mut self, bytes: usize) {
        self.used = self.used.saturating_sub(bytes);
    }

    /// What our residency has placed on the card. This is a *statement of fact* about the tier,
    /// not a reservation: the card's pages are ours to manage, and the title is only told how much
    /// of the fast class is in use so its picture matches the machine.
    pub fn note_gpu_used(&mut self, bytes: usize) {
        self.gpu_used = bytes.min(self.gpu_limit);
    }

    pub fn gpu_used(&self) -> usize {
        self.gpu_used
    }

    /// The card tier's room, as the title sees it.
    pub fn gpu_limit(&self) -> usize {
        self.gpu_limit
    }

    /// `XMemTransferMemory`'s one real case: the title gives memory back to the system.
    ///
    /// The size is rounded *up* to whole huge pages and refused if it would take the title's limit
    /// below what the title is already using - a limit under the use would make every later
    /// allocation fail, which is a worse place to be than refusing the transfer.
    pub fn transfer_to_system(&mut self, size: usize) -> bool {
        if size == 0 {
            return true;
        }
        let size = match size.checked_next_multiple_of(HUGE) {
            Some(s) => s,
            None => return false,
        };
        let moved = self
            .transferred
            .checked_add(size)
            .filter(|&t| self.title_room.saturating_sub(t) >= self.used);
        match moved {
            Some(t) => {
                self.transferred = t;
                true
            }
            None => false,
        }
    }

    pub fn transferred(&self) -> usize {
        self.transferred
    }

    /// Pages of the title's memory that have physical backing. Counted in huge pages, because that
    /// is what this API counts.
    pub fn physical_pages(&self, backed: usize) -> u32 {
        (backed / HUGE).min(u32::MAX as usize) as u32
    }

    /// The answer to give the title.
    pub fn working_set(&self, backed: usize) -> WorkingSet {
        WorkingSet {
            title_limit: self.title_limit(),
            title_used: self.used,
            // A retail console has no tools memory, and saying otherwise invites the title down
            // paths that only exist on development kits.
            tools_limit: 0,
            tools_used: 0,
            stack_used: self.stack_used.min(u32::MAX as u64) as u32,
            physical_pages: self.physical_pages(backed),
            gpu_optimal_limit: self.gpu_limit,
            gpu_optimal_used: self.gpu_used,
            tools_gpu_optimal_limit: 0,
            tools_gpu_optimal_used: 0,
            kernel_pool_used: self.kernel_used.min(u32::MAX as u64) as u32,
            kernel_pool_limit: self.kernel_limit.min(u32::MAX as u64) as u32,
        }
    }

    /// One line for the frame log, because the title's picture of its memory has to be visible in
    /// the same place the frame's cost is.
    pub fn line(&self, backed: usize) -> String {
        let mib = |n: usize| (n as f64 / (1 << 20) as f64).round();
        format!(
            "title tells itself {:.0} of {:.0} MiB, card tier {:.0} of {:.0} MiB, {} huge pages backed",
            mib(self.used),
            mib(self.title_limit()),
            mib(self.gpu_used),
            mib(self.gpu_limit),
            self.physical_pages(backed)
        )
    }
}

impl fmt::Display for WorkingSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "title {} of {} bytes, card {} of {}, {} physical pages",
            self.title_used, self.title_limit, self.gpu_optimal_used, self.gpu_optimal_limit, self.physical_pages
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger() -> Ledger {
        // A limit near the one the inspiration line reports for this title (13.5 GB) and the 12 GB
        // card on this machine; 13 GiB rather than 13.5 so the expected figures below are exact.
        Ledger::new(13 << 30, 12 << 30)
    }

    #[test]
    fn layout_matches_what_the_title_reads() {
        // The offsets are the ABI. Pinned by hand rather than derived from the struct, so that
        // reordering fields here fails a test instead of silently changing what the title thinks
        // its stack is using.
        assert_eq!(std::mem::offset_of!(WorkingSet, title_limit), 0);
        assert_eq!(std::mem::offset_of!(WorkingSet, title_used), 8);
        assert_eq!(std::mem::offset_of!(WorkingSet, tools_limit), 16);
        assert_eq!(std::mem::offset_of!(WorkingSet, tools_used), 24);
        assert_eq!(std::mem::offset_of!(WorkingSet, stack_used), 32);
        assert_eq!(std::mem::offset_of!(WorkingSet, physical_pages), 36);
        assert_eq!(std::mem::offset_of!(WorkingSet, gpu_optimal_limit), 40);
        assert_eq!(std::mem::offset_of!(WorkingSet, gpu_optimal_used), 48);
        assert_eq!(std::mem::offset_of!(WorkingSet, tools_gpu_optimal_limit), 56);
        assert_eq!(std::mem::offset_of!(WorkingSet, tools_gpu_optimal_used), 64);
        assert_eq!(std::mem::offset_of!(WorkingSet, kernel_pool_used), 72);
        assert_eq!(std::mem::offset_of!(WorkingSet, kernel_pool_limit), 76);
        assert_eq!(std::mem::size_of::<WorkingSet>(), 80);
    }

    #[test]
    fn the_title_is_told_its_own_memory_and_nothing_else() {
        // The trap this crate exists to avoid. This process holds tens of gigabytes right now; if
        // the answer ever reads the process commit, `title_used` becomes enormous, the title
        // believes it is over budget, and it stops streaming detail in. So the number must move
        // only when the title allocates.
        let mut l = ledger();
        let before = l.working_set(0).title_used;
        assert_eq!(before, 0, "a title that has allocated nothing must be told nothing");
        assert!(l.allocate(4 << 30));
        assert_eq!(l.working_set(0).title_used, 4 << 30);
        // And it must stay the title's own even while the machine is far busier than that.
        let held = vec![0u8; 64 << 20];
        assert_eq!(l.working_set(0).title_used, 4 << 30);
        assert_eq!(held.len(), 64 << 20);
    }

    #[test]
    fn an_allocation_over_the_reported_limit_is_refused() {
        let mut l = ledger();
        assert!(l.allocate(13 << 30));
        assert!(!l.allocate(1), "the title is at the limit it was just told");
        // The refusal must not have half-applied anything.
        assert_eq!(l.title_used(), 13 << 30);
    }

    #[test]
    fn freeing_more_than_was_allocated_clamps() {
        let mut l = ledger();
        assert!(l.allocate(HUGE));
        l.free(4 << 30);
        assert_eq!(l.title_used(), 0, "a wrapped use would read as a huge allocation to the title");
        assert!(l.allocate(HUGE), "and the ledger still works afterwards");
    }

    #[test]
    fn a_transfer_lowers_the_limit_the_title_is_told() {
        let mut l = ledger();
        assert!(l.transfer_to_system(2 << 30));
        assert_eq!(l.title_limit(), 11 << 30);
        // Rounded up to whole huge pages, as the API counts them.
        let mut l2 = ledger();
        assert!(l2.transfer_to_system(HUGE + 1));
        assert_eq!(l2.transferred(), 2 * HUGE);
    }

    #[test]
    fn a_transfer_never_takes_the_limit_under_the_use() {
        let mut l = ledger();
        assert!(l.allocate(10 << 30));
        assert!(!l.transfer_to_system(6 << 30), "that would leave the title over its own limit");
        // The refused transfer changed nothing.
        assert_eq!(l.title_limit(), 13 << 30);
        // A smaller one is fine, right up to the edge.
        assert!(l.transfer_to_system(3 << 30));
        assert_eq!(l.title_limit(), 10 << 30);
        assert_eq!(l.title_used(), 10 << 30);
    }

    #[test]
    fn the_card_tier_is_reported_as_the_fast_class() {
        let mut l = ledger();
        l.note_gpu_used(7 << 30);
        let w = l.working_set(0);
        assert_eq!(w.gpu_optimal_used, 7 << 30);
        assert_eq!(w.gpu_optimal_limit, 12 << 30);
        // A claim larger than the card is a bug in the caller, and is reported as the card's size
        // rather than as something the title will try to allocate.
        l.note_gpu_used(40 << 30);
        assert_eq!(l.working_set(0).gpu_optimal_used, 12 << 30);
    }

    #[test]
    fn a_retail_console_has_no_tools_memory() {
        let l = ledger();
        let w = l.working_set(0);
        assert_eq!(w.tools_limit, 0);
        assert_eq!(w.tools_used, 0);
        assert_eq!(w.tools_gpu_optimal_limit, 0);
    }

    #[test]
    fn physical_pages_are_counted_in_huge_pages() {
        let l = ledger();
        assert_eq!(l.physical_pages(512 << 20), 256);
        assert_eq!(l.physical_pages(HUGE - 1), 0, "a partial page is not a page");
    }

    #[test]
    fn the_frame_line_says_what_the_title_sees() {
        let mut l = ledger();
        assert!(l.allocate(3 << 30));
        l.note_gpu_used(5 << 30);
        let line = l.line(2 << 30);
        assert!(line.contains("3072 of 13312 MiB"), "{line}");
        assert!(line.contains("5120 of 12288 MiB"), "{line}");
        assert!(line.contains("1024 huge pages"), "{line}");
    }

    #[test]
    fn a_committed_page_is_graphics_and_keeps_what_the_host_said() {
        let host = MemoryBasicInformation {
            base_address: 0x7000 as *mut core::ffi::c_void,
            allocation_base: 0x7000 as *mut core::ffi::c_void,
            allocation_protect: PAGE_READWRITE,
            _pad0: 0,
            region_size: 4096,
            state: MEM_COMMIT,
            protect: PAGE_READWRITE,
            kind: MEM_PRIVATE,
        _pad1: 0,
};
        let answer = basic_information(Some(host), None).expect("the host spoke");
        assert_eq!(answer.flags, GRAPHICS);
        assert_eq!(answer.host.region_size, 4096);
        assert_eq!(answer.host.state, MEM_COMMIT);
        assert_eq!(answer.tag_code, 0);
        assert_eq!(answer.tag, [0; 4]);
    }

    #[test]
    fn memory_we_handed_out_is_committed_even_when_the_host_is_thin_about_it() {
        // A free report from the host, and the address is one of ours with a known extent.
        let free = MemoryBasicInformation {
            base_address: core::ptr::null_mut(),
            allocation_base: core::ptr::null_mut(),
            allocation_protect: 0,
            _pad0: 0,
            region_size: 0,
            state: 0,
            protect: 0,
            kind: 0,
        _pad1: 0,
};
        let answer = basic_information(Some(free), Some((0x1_0000, 0x20_0000)))
            .expect("we know this range");
        assert_eq!(answer.host.state, MEM_COMMIT);
        assert_eq!(answer.host.region_size, 2 << 20, "the extent we handed out");
        assert_eq!(answer.flags, GRAPHICS);
        // And with no host answer at all, ours is still an answer.
        assert!(basic_information(None, Some((0x1_0000, 0x20_0000))).is_some());
    }

    #[test]
    fn an_address_nothing_can_speak_for_is_refused_not_invented() {
        assert!(basic_information(None, None).is_none());
        // A free region with no extent is not an answer either: the caller sizes a buffer from it.
        let empty = MemoryBasicInformation {
            base_address: core::ptr::null_mut(),
            allocation_base: core::ptr::null_mut(),
            allocation_protect: 0,
            _pad0: 0,
            region_size: 0,
            state: 0,
            protect: 0,
            kind: 0,
        _pad1: 0,
};
        assert!(basic_information(Some(empty), None).is_none());
    }

    #[test]
    fn a_free_run_the_host_gave_is_relayed_without_the_graphics_flag() {
        let free = MemoryBasicInformation {
            base_address: 0x9_0000 as *mut core::ffi::c_void,
            allocation_base: core::ptr::null_mut(),
            allocation_protect: 0,
            _pad0: 0,
            region_size: 0x1000_0000,
            state: 0,
            protect: 0,
            kind: 0,
        _pad1: 0,
};
        let answer = basic_information(Some(free), None).expect("a free run is an answer");
        assert_eq!(answer.flags, 0, "nothing is committed, so nothing is graphics");
        assert_eq!(answer.host.region_size, 0x1000_0000, "the host's extent, not ours");
    }
}
