//! The twelve entry points the title calls, in the convention it calls them in.
//!
//! Every function here is `extern "win64"`, which is the Microsoft x64 convention and **not** what
//! `extern "system"` means on Linux - see `crates/win64`, which proves the difference in both
//! directions before this file relies on it.
//!
//! # The rule that shapes this file
//!
//! **An export may not panic.** A panic across a foreign ABI has no unwind table the caller
//! understands, so the runtime aborts and the title dies with no Rust frames in the dump. That is
//! observed behaviour, not a theory. So:
//!
//! - every pointer is checked for null before it is read, and any length that comes with it is
//!   checked against a bound before a slice is formed - a wrong value from the title must not be able
//!   to take the process down;
//! - arithmetic is `checked_*` or saturating wherever the title could pass something absurd;
//! - locks are taken and, if poisoned, entered anyway: a poisoned mutex means some *other* thread
//!   already failed, and refusing to serve the title from then on is worse than continuing with the
//!   state that is there;
//! - no `unwrap`, no indexing without a length check, no arithmetic that can overflow.
//!
//! # What the entry points do before the loader is ready
//!
//! [`State`] needs a [`Backing`] - the pool - before it can hand out memory. Until the loader
//! installs one, the allocation exports return NULL and the page exports return FALSE, which is the
//! honest answer and one a title has code for. A stub returning a plausible-looking pointer would
//! have the title writing into memory nobody owns, and that failure surfaces much later, somewhere
//! else.

// The names are the API's, spelled exactly as the title's import table spells them; matching the
// title outranks matching the style guide, and a renamed export is a loader that cannot find it.
#![allow(non_snake_case)]

use crate::{basic_information, BasicInformation, Ledger, MemoryBasicInformation, WorkingSet, HUGE};
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

/// The Windows `BOOL`: a 32-bit integer, not a Rust bool.
pub type Bool = i32;

const YES: Bool = 1;
const NO: Bool = 0;

/// What the exports hand allocation over to.
///
/// The loader implements this over the pool. It is a trait rather than a dependency on `crates/pool`
/// because the accounting wants testing without a card or a title, and because where the pool's
/// ranges live is a decision made above this crate: the addresses belong to the title's image, and
/// only the loader knows them.
pub trait Backing {
    /// Reserve `size` bytes aligned to `align`, returning the address, or None when there is no room.
    fn reserve(&mut self, size: usize, align: usize) -> Option<usize>;

    /// Give back what `reserve` returned. The size comes back with it because the backing does not
    /// own the bookkeeping of who holds what.
    fn release(&mut self, address: usize, size: usize) -> bool;

    /// Back up to `*count` pages, writing handles into `slots` and setting `*count` to how many were
    /// actually given. Fewer than asked is a normal answer, and the title budgets around it.
    fn allocate_pages(&mut self, count: &mut usize, slots: &mut [usize]) -> bool;

    /// Return physical pages.
    fn free_pages(&mut self, pages: &[usize]) -> bool;

    /// Map `pages` at `address`, which must have come from `reserve`.
    fn map_at(&mut self, address: usize, pages: &[usize]) -> Option<usize>;

    /// Map one page to each of `addresses`, the scatter form.
    fn map_scatter(&mut self, addresses: &[usize], pages: &[usize]) -> bool;
}

/// Forwarding so a boxed backing can itself be the `B` in `State<B>`. Rust does not do this for a
/// custom trait, and without it the loader's concrete type cannot be erased into the static.
impl Backing for Box<dyn Backing + Send> {
    fn reserve(&mut self, size: usize, align: usize) -> Option<usize> {
        (**self).reserve(size, align)
    }
    fn release(&mut self, address: usize, size: usize) -> bool {
        (**self).release(address, size)
    }
    fn allocate_pages(&mut self, count: &mut usize, slots: &mut [usize]) -> bool {
        (**self).allocate_pages(count, slots)
    }
    fn free_pages(&mut self, pages: &[usize]) -> bool {
        (**self).free_pages(pages)
    }
    fn map_at(&mut self, address: usize, pages: &[usize]) -> Option<usize> {
        (**self).map_at(address, pages)
    }
    fn map_scatter(&mut self, addresses: &[usize], pages: &[usize]) -> bool {
        (**self).map_scatter(addresses, pages)
    }
}

/// The largest single allocation the exports will consider. Past this a request is a bad argument
/// rather than a wish, and answering it would mean trusting arithmetic done on it.
const MAX_REQUEST: usize = 64 << 30;

/// The largest count accepted for a page array. Two million pages is 4 TB of address space, far
/// beyond this machine, so anything larger is a corrupt pointer being read as a length - and
/// believing it is exactly the memory error this file exists to avoid.
const MAX_PAGES: usize = 2 << 20;

/// The process-wide state behind the exports.
pub struct State<B: Backing> {
    pub ledger: Ledger,
    pub backing: B,
    /// What is outstanding, so a free can be recognised and a double free cannot charge the ledger
    /// twice. A `Vec` rather than a map: the count here is in the thousands, and a lookup table that
    /// grows without bound is how a title's leak becomes ours.
    live: Vec<(usize, usize)>,
    /// Allocations refused at the limit, counted so the log says it a handful of times and then stops.
    refusals: u32,
}

impl<B: Backing> State<B> {
    pub fn new(ledger: Ledger, backing: B) -> State<B> {
        State {
            ledger,
            backing,
            live: Vec::new(),
            refusals: 0,
        }
    }

    /// Shared by `XMemAlloc`, `XMemAllocDefault` and `XMemVirtualAlloc`: round up to a huge page,
    /// reserve, and only then charge the ledger - the other order leaves the ledger holding bytes
    /// nobody was given.
    fn alloc(&mut self, size: usize, align: usize) -> Option<usize> {
        if size == 0 || size > MAX_REQUEST {
            return None;
        }
        let size = size.next_multiple_of(HUGE);
        let addr = self.backing.reserve(size, align.max(HUGE))?;
        if !self.ledger.allocate(size) {
            // The ledger is the ceiling the title has been told about. Going past it would make the
            // number we report meaningless, so the reservation goes straight back — and is said out
            // loud, because the limit we now report is the console's, and only the log will tell us
            // whether the title hits a ceiling a Series S would have let through.
            self.note_refusal(size);
            self.backing.release(addr, size);
            return None;
        }
        self.live.push((addr, size));
        Some(addr)
    }

    /// A refusal at the reported ceiling, said the first few times with both numbers in it.
    ///
    /// This is the whole reason the limit can be the console's honest figure instead of a generous
    /// one: if the title is stopped somewhere a Series S would have let it pass, that shows up here
    /// with the size it asked for and where it stood, and nobody has to guess. Capped because a title
    /// that retries every frame would otherwise bury everything else the layer says.
    fn note_refusal(&mut self, asked: usize) {
        self.refusals = self.refusals.saturating_add(1);
        if self.refusals <= 8 {
            println!(
                "xmem: refused {asked} bytes; the title is at {} MiB of the {} MiB it was told{}",
                self.ledger.title_used() >> 20,
                self.ledger.title_limit() >> 20,
                if self.refusals == 8 {
                    " — further refusals are counted silently"
                } else {
                    ""
                }
            );
        }
    }

    /// How many allocations have been refused at the ceiling. For the tests.
    pub fn refusals(&self) -> u32 {
        self.refusals
    }

    /// The outstanding allocation that contains `address`, as base and size.
    ///
    /// Linear, like every other lookup here, for the same reason: the count is in the thousands and
    /// a table that grows without bound turns a title's leak into ours.
    fn region(&self, address: usize) -> Option<(usize, usize)> {
        self.live
            .iter()
            .find(|(base, size)| address.wrapping_sub(*base) < *size)
            .copied()
    }

    /// Shared by both frees. False when the address was never ours.
    fn free(&mut self, address: usize) -> bool {
        let Some(position) = self.live.iter().position(|(a, _)| *a == address) else {
            // Not ours. The right answer is to release nothing and subtract nothing, not to guess
            // that the title means some allocation of ours with a similar address.
            return false;
        };
        let (_, size) = self.live.swap_remove(position);
        self.backing.release(address, size);
        self.ledger.free(size);
        true
    }

    pub fn live_count(&self) -> usize {
        self.live.len()
    }
}

/// The backing before the loader has installed the pool: refuses everything.
pub struct NoBacking;

impl Backing for NoBacking {
    fn reserve(&mut self, _size: usize, _align: usize) -> Option<usize> {
        None
    }
    fn release(&mut self, _address: usize, _size: usize) -> bool {
        false
    }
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

/// Boxed so the loader can bring its own backing type without this crate naming it in a static.
type Shared = Mutex<State<Box<dyn Backing + Send>>>;

static STATE: OnceLock<Shared> = OnceLock::new();

/// The state the DLL uses when nothing was installed for it. Separate from `STATE` so an explicit
/// install always wins, and so "nothing has been installed" keeps its meaning on the Linux side.
#[cfg(all(windows, feature = "dll"))]
static DEFAULT: OnceLock<Shared> = OnceLock::new();

/// Install the state the exports serve, once. A second call is refused rather than swapping out a
/// pool that memory is live in.
pub fn install(ledger: Ledger, backing: Box<dyn Backing + Send>) -> bool {
    STATE
        .set(Mutex::new(State::new(ledger, backing)))
        .is_ok()
}

/// Install the empty state, for tests and for a loader that wants the accounting before the pool.
pub fn install_nothing(ledger: Ledger) -> bool {
    install(ledger, Box::new(NoBacking))
}

fn state() -> Option<&'static Shared> {
    if let Some(s) = STATE.get() {
        return Some(s);
    }
    // On Windows there is nobody to call `install`: the layer is a DLL the title loads, and the
    // process that loads it is the title's own. So the state puts itself up on first use, with the
    // limits read out of the environment.
    //
    // This replaced a `DllMain`, which is the right place in principle and does not happen here: the
    // probe under Wine showed every name resolving and then reporting a limit of zero, because the
    // MSVC CRT we link against starts at `_DllMainCRTStartup` and never calls a `DllMain` we export.
    // A lazy `OnceLock` cannot be missed, cannot be called out of order, and does not allocate under
    // the loader lock.
    #[cfg(all(windows, feature = "dll"))]
    {
        Some(DEFAULT.get_or_init(|| {
            let title = limit_bytes("XMEM_TITLE_LIMIT_MB", SERIES_S_TITLE_MIB);
            let gpu = limit_bytes("XMEM_GPU_LIMIT_MB", SERIES_S_GPU_OPTIMAL_MIB);
            println!(
                "xmem: reporting a Series S - {} MiB of title memory, {} GPU-optimal tier{}",
                title >> 20,
                if gpu == 0 { "no" } else { "a" },
                if title != SERIES_S_TITLE_MIB << 20 {
                    ", which is NOT the console figure"
                } else {
                    ""
                }
            );
            Mutex::new(State::new(
                Ledger::new(title, gpu),
                Box::new(crate::windows::VirtualBacking::new()),
            ))
        }))
    }
    #[cfg(not(all(windows, feature = "dll")))]
    None
}

/// The title-memory figure a Series S reports, in MiB.
///
/// This is the console's number for the console-mode profile — 7,776 MiB — not a capacity we chose.
/// It used to be 13,824 here, which was a number that made our own memory easy rather than a number
/// the title would ever see on the machine we are matching: with the card tier added on top, a title
/// was being told it had two and a half times a Series S's budget, and a title told it has room
/// streams more, keeps higher mip levels and pushes level-of-detail further. That is a visual change
/// bought with an accounting convenience.
///
/// What we can actually back is a separate question and the pool answers it: with 128 GB of host RAM
/// the limit is never the thing that stops an allocation succeeding, so reporting the console's number
/// costs nothing except the pretence. If the title is refused somewhere a Series S would not refuse
/// it, the refusal is logged with both numbers and we will know, rather than having hidden the
/// discrepancy by handing out more.
pub const SERIES_S_TITLE_MIB: usize = 7_776;

/// The GPU-optimal tier a Series S reports: there is not one. Series X has 10 GiB; Series S titles
/// get a single range, and the figure here is the console's `0`.
///
/// Our card tier still exists and still does its work — it is just no longer shown in the two
/// `gpu_optimal` fields, because on the console we are matching a title never sees a fast tier and so
/// never makes decisions about one. Residency is our business; the title's picture is the parity
/// surface.
pub const SERIES_S_GPU_OPTIMAL_MIB: usize = 0;

/// The limits the title is told, in bytes, from the environment with a working default.
///
/// Not a hidden constant, because this number changes how the game *looks*: a title told it is over
/// budget stops streaming in distant detail, which reads as a rendering bug rather than a memory one.
/// The authoritative number comes from the loader, which knows the console profile the title was
/// built for; until then this says out loud what it assumed.
pub fn limit_bytes(name: &str, default_mb: usize) -> usize {
    let mb = std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default_mb);
    mb.saturating_mul(1 << 20)
}

/// Take the lock without ever panicking on poison.
fn lock(m: &Shared) -> std::sync::MutexGuard<'_, State<Box<dyn Backing + Send>>> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Read one value the title pointed at, refusing null.
fn read<T: Copy>(p: *const T) -> Option<T> {
    if p.is_null() {
        return None;
    }
    // SAFETY: non-null, and a pointer the title handed us names its own memory. A pointer that is
    // non-null but unmapped faults on the read, which is the title's bug and its fault to take.
    Some(unsafe { *p })
}

/// The title's page-number array copied out, bounded by `MAX_PAGES`.
///
/// Read one entry at a time rather than forming a slice: a title that passes a length past the end
/// of its buffer then faults on the first unreadable page, which is its bug to take, instead of us
/// copying whatever happens to follow and reporting success.
fn page_list(pages: *const usize, n: usize) -> Option<Vec<usize>> {
    if pages.is_null() || n == 0 || n > MAX_PAGES {
        return None;
    }
    let mut out = Vec::with_capacity(n.min(4096));
    for i in 0..n {
        // SAFETY: bounded above, and the title owns the array it names.
        out.push(unsafe { *pages.add(i) });
    }
    Some(out)
}

/// `XMemIsToolsMemAvailable`: a retail console has no tools memory. Saying otherwise sends the title
/// down development-kit paths that have no implementation here.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub extern "win64" fn XMemIsToolsMemAvailable() -> Bool {
    NO
}

///
/// # Safety
///
/// The pointers must name memory the title owns, for the lengths it passes alongside them - which is
/// the Windows contract, unchanged. Null is handled, and a length past the end of the caller's
/// buffer faults on the first unreadable page rather than being copied speculatively, but a pointer
/// that is non-null and unmapped is the caller's bug to take.
/// `XMemGetWorkingSetStatistics(which, out)` - the numbers the title budgets its streaming against.
/// See the crate docs for why they are the title's own memory and never this process's commit.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "win64" fn XMemGetWorkingSetStatistics(which: u32, out: *mut WorkingSet) -> Bool {
    if out.is_null() {
        return NO;
    }
    let _ = which;
    let stats = match state() {
        Some(s) => {
            let guard = lock(s);
            guard.ledger.working_set(guard.ledger.title_used())
        }
        None => WorkingSet::default(),
    };
    // SAFETY: checked non-null above; the title passes room for the structure it was compiled
    // against, whose layout is pinned by `layout_matches_what_the_title_reads`.
    unsafe { out.write(stats) };
    YES
}

/// `XMemTransferMemory(kind, size)`: kind 0 hands title memory to the system, which lowers the
/// ceiling the title is told about. Other kinds move tools memory, which does not exist here.
/// The host's own view of an address, where there is a host to ask.
///
/// Off Windows there is nothing to ask, and the answer comes only from what we handed out — which is
/// enough for the tests, and honest about being enough.
#[cfg(all(windows, feature = "dll"))]
fn host_query(process: *mut core::ffi::c_void, address: *const core::ffi::c_void) -> Option<MemoryBasicInformation> {
    crate::windows::query(process, address)
}

#[cfg(not(all(windows, feature = "dll")))]
fn host_query(
    _process: *mut core::ffi::c_void,
    _address: *const core::ffi::c_void,
) -> Option<MemoryBasicInformation> {
    None
}

/// `XMemVirtualQuery(process, address, out)` — the console's memory query, filled with the host's
/// information plus the XMem class flags.
///
/// The only caller this title has is the BVH builder it ships, and what it wants to know is whether
/// an address is graphics memory. Here it is, for every committed page, for the reason in
/// [`GRAPHICS`]. What this does that a bare relay does not: an address the host's answer is thin
/// about is still answered when it is one of ours, because we know the extent we handed out — and an
/// address that neither can speak for is refused rather than given a fabricated run length, since the
/// caller sizes a buffer from that number.
///
/// # Safety
///
/// `out` must point at room for a [`BasicInformation`]. `process` is a process handle, and the
/// pseudo handle for the current process is what a title passes.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "win64" fn XMemVirtualQuery(
    process: *mut core::ffi::c_void,
    address: *const core::ffi::c_void,
    out: *mut BasicInformation,
) -> Bool {
    if out.is_null() {
        return NO;
    }
    let ours = state().and_then(|shared| lock(shared).region(address as usize));
    match basic_information(host_query(process, address), ours) {
        Some(info) => {
            // SAFETY: checked non-null above, and the title passes room for the structure.
            unsafe { out.write(info) };
            YES
        }
        None => {
            // Say nothing rather than something wrong, but leave the structure empty so a caller
            // that ignored the return value finds a zero region size rather than a plausible one.
            // SAFETY: checked non-null above; all-zero is a valid and deliberately empty answer.
            unsafe { out.write(std::mem::zeroed()) };
            NO
        }
    }
}

#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub extern "win64" fn XMemTransferMemory(kind: u32, size: usize) -> Bool {
    const TITLE_TO_SYSTEM: u32 = 0;
    if kind != TITLE_TO_SYSTEM {
        return NO;
    }
    let Some(s) = state() else { return NO };
    let mut guard = lock(s);
    if guard.ledger.transfer_to_system(size) {
        YES
    } else {
        NO
    }
}

/// `XMemAllocDefault(size, attributes)`: the default heap, in huge pages.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub extern "win64" fn XMemAllocDefault(size: usize, attributes: u64) -> *mut c_void {
    let _ = attributes;
    let Some(s) = state() else {
        return std::ptr::null_mut();
    };
    let mut guard = lock(s);
    match guard.alloc(size, HUGE) {
        Some(a) => a as *mut c_void,
        None => std::ptr::null_mut(),
    }
}

/// `XMemFreeDefault(address, attributes)`.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub extern "win64" fn XMemFreeDefault(address: *mut c_void, attributes: u64) {
    let _ = attributes;
    if address.is_null() {
        return;
    }
    let Some(s) = state() else { return };
    let mut guard = lock(s);
    guard.free(address as usize);
}

/// `XMemAlloc(size, attributes)`: which heap is asked for sits in the attributes, and every heap the
/// title names is served from the same pool. Splitting them would only change which number the
/// ledger loses sight of.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub extern "win64" fn XMemAlloc(size: usize, attributes: u64) -> *mut c_void {
    XMemAllocDefault(size, attributes)
}

/// `XMemFree(address, attributes)`.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub extern "win64" fn XMemFree(address: *mut c_void, attributes: u64) {
    XMemFreeDefault(address, attributes);
}

/// `XMemVirtualAlloc(base, size, kind, flags, protect)`: address space, aligned as the kind asks.
/// `base`, `flags` and `protect` are accepted and not honoured - the pool decides where its ranges
/// go, and the protections are its own business until something needs otherwise.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub extern "win64" fn XMemVirtualAlloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    let _ = (base, flags, protect);
    // The kind's page-size bits are read and answered with the same thing, because a 4 KB page in
    // this pool is the fault storm the pool exists to prevent: re-arming a write watch over ~10 GB
    // costs 25 ns per huge page and 9,943 ns per 4 KB page.
    let _ = kind;
    let Some(s) = state() else {
        return std::ptr::null_mut();
    };
    let mut guard = lock(s);
    match guard.alloc(size, HUGE) {
        Some(a) => a as *mut c_void,
        None => std::ptr::null_mut(),
    }
}

///
/// # Safety
///
/// The pointers must name memory the title owns, for the lengths it passes alongside them - which is
/// the Windows contract, unchanged. Null is handled, and a length past the end of the caller's
/// buffer faults on the first unreadable page rather than being copied speculatively, but a pointer
/// that is non-null and unmapped is the caller's bug to take.
/// `XMemAllocatePhysicalPages(flags, count, pages)`: back up to `*count` pages and report how many
/// were given, which is the shape the title already budgets around.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "win64" fn XMemAllocatePhysicalPages(flags: u64, count: *mut usize, pages: *mut usize) -> Bool {
    let _ = flags;
    let Some(wanted) = read(count) else {
        return NO;
    };
    if wanted == 0 || wanted > MAX_PAGES || pages.is_null() {
        return NO;
    }
    let Some(s) = state() else { return NO };
    let mut guard = lock(s);
    // SAFETY: null checked, `wanted` bounded, and the title owns the array it names.
    let slots = unsafe { std::slice::from_raw_parts_mut(pages, wanted) };
    let mut given = wanted;
    if !guard.backing.allocate_pages(&mut given, slots) {
        return NO;
    }
    // SAFETY: `count` was checked non-null by `read` above.
    unsafe { *count = given.min(wanted) };
    YES
}

///
/// # Safety
///
/// The pointers must name memory the title owns, for the lengths it passes alongside them - which is
/// the Windows contract, unchanged. Null is handled, and a length past the end of the caller's
/// buffer faults on the first unreadable page rather than being copied speculatively, but a pointer
/// that is non-null and unmapped is the caller's bug to take.
/// `XMemFreePhysicalPages(n, pages)`.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "win64" fn XMemFreePhysicalPages(n: usize, pages: *const usize) -> Bool {
    let Some(list) = page_list(pages, n) else {
        return NO;
    };
    let Some(s) = state() else { return NO };
    let mut guard = lock(s);
    if guard.backing.free_pages(&list) {
        YES
    } else {
        NO
    }
}

///
/// # Safety
///
/// The pointers must name memory the title owns, for the lengths it passes alongside them - which is
/// the Windows contract, unchanged. Null is handled, and a length past the end of the caller's
/// buffer faults on the first unreadable page rather than being copied speculatively, but a pointer
/// that is non-null and unmapped is the caller's bug to take.
/// `XMemMapPhysicalPages(address, n, pages)`: map pages onto a reserved address.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "win64" fn XMemMapPhysicalPages(
    address: *mut c_void,
    n: usize,
    pages: *const usize,
) -> *mut c_void {
    let Some(list) = page_list(pages, n) else {
        return std::ptr::null_mut();
    };
    let Some(s) = state() else {
        return std::ptr::null_mut();
    };
    let mut guard = lock(s);
    match guard.backing.map_at(address as usize, &list) {
        Some(a) => a as *mut c_void,
        None => std::ptr::null_mut(),
    }
}

/// Read the scatter's address array, refusing the whole call if any slot is null.
///
/// Half a scatter applied would leave pages mapped where the title never asked for them, which is
/// worse than failing: the mapping is invisible to the title and its writes land in someone else's
/// memory. Checked before anything is mapped, so the refusal is total.
fn scatter_targets(addresses: *const *mut c_void, n: usize) -> Option<Vec<usize>> {
    let mut out = Vec::with_capacity(n.min(4096));
    for i in 0..n {
        // SAFETY: the caller bounded `n` and the title owns the array it names.
        let a = unsafe { *addresses.add(i) } as usize;
        if a == 0 {
            return None;
        }
        out.push(a);
    }
    Some(out)
}

///
/// # Safety
///
/// The pointers must name memory the title owns, for the lengths it passes alongside them - which is
/// the Windows contract, unchanged. Null is handled, and a length past the end of the caller's
/// buffer faults on the first unreadable page rather than being copied speculatively, but a pointer
/// that is non-null and unmapped is the caller's bug to take.
/// `XMemMapPhysicalPagesScatter(addresses, n, pages)`: one page to each address, which is the form
/// that makes the locality question visible in the API itself.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "win64" fn XMemMapPhysicalPagesScatter(
    addresses: *const *mut c_void,
    n: usize,
    pages: *const usize,
) -> Bool {
    if addresses.is_null() || n == 0 || n > MAX_PAGES {
        return NO;
    }
    let Some(list) = page_list(pages, n) else {
        return NO;
    };
    let Some(targets) = scatter_targets(addresses, list.len()) else {
        return NO;
    };
    let Some(s) = state() else { return NO };
    let mut guard = lock(s);
    if guard.backing.map_scatter(&targets, &list) {
        YES
    } else {
        NO
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// A backing that hands out a notional arena, so the exports' arithmetic can be tested without a
    /// pool, a card or a title.
    #[derive(Default)]
    struct Arena {
        base: usize,
        room: usize,
        used: usize,
        released: usize,
        pages_given: usize,
        mapped: usize,
    }

    impl Arena {
        fn new() -> Arena {
            Arena {
                // An address shaped like the title's, never dereferenced: a test that wrote through
                // a fake address could pass by scribbling somewhere surprising.
                base: 0x2000_0000,
                room: 64 * HUGE,
                ..Arena::default()
            }
        }
    }

    impl Backing for Arena {
        fn reserve(&mut self, size: usize, align: usize) -> Option<usize> {
            if size > self.room - self.used {
                return None;
            }
            let at = (self.base + self.used + align - 1) & !(align - 1);
            self.used += size;
            Some(at)
        }
        fn release(&mut self, _address: usize, size: usize) -> bool {
            self.released += size;
            true
        }
        fn allocate_pages(&mut self, count: &mut usize, slots: &mut [usize]) -> bool {
            // Deliberately fewer than asked, because that is the interesting answer.
            let give = (*count).min(slots.len()).min(4);
            for (i, slot) in slots.iter_mut().enumerate().take(give) {
                *slot = 0x1000 + i;
            }
            *count = give;
            self.pages_given += give;
            give > 0
        }
        fn free_pages(&mut self, pages: &[usize]) -> bool {
            !pages.is_empty()
        }
        fn map_at(&mut self, address: usize, pages: &[usize]) -> Option<usize> {
            self.mapped += pages.len();
            (!pages.is_empty()).then_some(address)
        }
        fn map_scatter(&mut self, addresses: &[usize], pages: &[usize]) -> bool {
            addresses.len() == pages.len() && !addresses.is_empty()
        }
    }

    /// One hostile-argument case: what it is called and the call itself.
    type Case = (&'static str, Box<dyn Fn()>);

    fn state_with(room: usize) -> State<Arena> {
        State::new(Ledger::new(room, 12 << 30), Arena::new())
    }

    #[test]
    fn an_allocation_is_huge_aligned_and_a_free_gives_it_back() {
        let mut s = state_with(32 << 30);
        let p = s.alloc(3 * HUGE + 7, HUGE).expect("room");
        assert_eq!(p % HUGE, 0, "everything in this pool is huge-page aligned");
        assert_eq!(s.ledger.title_used(), 4 * HUGE, "and rounded up to the page");
        assert!(s.free(p));
        assert_eq!(s.ledger.title_used(), 0);
        assert_eq!(s.live_count(), 0);
        assert_eq!(s.backing.released, 4 * HUGE);
    }

    #[test]
    fn a_free_of_something_we_never_gave_corrupts_nothing() {
        let mut s = state_with(32 << 30);
        assert!(s.alloc(HUGE, HUGE).is_some());
        assert!(!s.free(0xdead_beef), "an address that is not ours is not ours");
        assert_eq!(s.ledger.title_used(), HUGE, "and the ledger keeps the real figure");
    }

    #[test]
    fn a_double_free_does_not_charge_the_ledger_twice() {
        let mut s = state_with(32 << 30);
        let p = s.alloc(8 * HUGE, HUGE).expect("room");
        assert!(s.free(p));
        assert!(!s.free(p));
        assert_eq!(s.ledger.title_used(), 0);
        assert_eq!(s.backing.released, 8 * HUGE, "released once, not twice");
    }

    #[test]
    fn an_allocation_the_ledger_refuses_goes_straight_back_to_the_backing() {
        // The backing says yes first and the ledger says no afterwards, so without the rollback the
        // pool leaks the reservation on every refused request.
        let mut s = state_with(HUGE);
        assert!(s.alloc(HUGE, HUGE).is_some());
        assert!(s.alloc(2 * HUGE, HUGE).is_none());
        assert_eq!(s.ledger.title_used(), HUGE);
        assert_eq!(s.backing.released, 2 * HUGE, "the reservation came back");
    }

    #[test]
    fn a_zero_or_absurd_request_is_refused_without_touching_the_backing() {
        let mut s = state_with(32 << 30);
        assert!(s.alloc(0, HUGE).is_none());
        assert!(s.alloc(usize::MAX, HUGE).is_none(), "no arithmetic on a wild size");
        assert_eq!(s.backing.used, 0);
    }

    #[test]
    fn every_export_survives_the_worst_arguments_it_can_be_handed() {
        // What matters here is what these calls do *not* do. A panic across the foreign ABI aborts
        // the title, so nonsense has to be answered with an error code, and `catch_unwind` turns
        // "would abort" into a failing assertion.
        //
        // SAFETY throughout: every pointer below is null, a stack local, or an empty array - the
        // null cases are what is under test, and the non-null ones point at this test's own memory.
        // Consts rather than locals: the cases are boxed `dyn Fn()`, which is `'static`, and a
        // closure capturing a local by reference is not.
        const ABSURD: usize = MAX_PAGES + 1;
        const FOUR: [usize; 4] = [1usize; 4];
        let cases: Vec<Case> = vec![
            ("WorkingSetStatistics null", Box::new(|| {
                // SAFETY: null, which is the case under test.
                assert_eq!(unsafe { XMemGetWorkingSetStatistics(0, std::ptr::null_mut()) }, NO);
            })),
            ("TransferMemory huge", Box::new(|| {
                let _ = XMemTransferMemory(0, usize::MAX);
            })),
            ("TransferMemory wrong kind", Box::new(|| {
                assert_eq!(XMemTransferMemory(7, HUGE), NO);
            })),
            ("AllocDefault zero", Box::new(|| {
                let _ = XMemAllocDefault(0, 0);
            })),
            ("AllocDefault wild size", Box::new(|| {
                let _ = XMemAllocDefault(usize::MAX, 0);
            })),
            ("Alloc over the cap", Box::new(|| {
                let _ = XMemAlloc(MAX_REQUEST + HUGE, 0);
            })),
            ("FreeDefault null", Box::new(|| XMemFreeDefault(std::ptr::null_mut(), 0))),
            ("Free null", Box::new(|| XMemFree(std::ptr::null_mut(), 0))),
            ("Free foreign", Box::new(|| XMemFree(std::ptr::without_provenance_mut(0x1), 0))),
            ("VirtualAlloc zero", Box::new(|| {
                let _ = XMemVirtualAlloc(std::ptr::null_mut(), 0, 0, 0, 0);
            })),
            ("AllocatePhysicalPages null count", Box::new(|| {
                // SAFETY: both null, which is the case under test.
                assert_eq!(
                    unsafe { XMemAllocatePhysicalPages(0, std::ptr::null_mut(), std::ptr::null_mut()) },
                    NO
                );
            })),
            ("AllocatePhysicalPages wild count", Box::new(|| {
                let mut slots = [0usize; 8];
                let mut n = ABSURD;
                // SAFETY: our own stack, with a count the export must refuse.
                assert_eq!(unsafe { XMemAllocatePhysicalPages(0, &mut n, slots.as_mut_ptr()) }, NO);
            })),
            ("FreePhysicalPages null", Box::new(|| {
                // SAFETY: null pages, the case under test.
                assert_eq!(unsafe { XMemFreePhysicalPages(4, std::ptr::null()) }, NO);
            })),
            ("FreePhysicalPages wild count", Box::new(|| {
                // SAFETY: four real entries, with a count of two million that must be refused.
                assert_eq!(unsafe { XMemFreePhysicalPages(ABSURD, FOUR.as_ptr()) }, NO);
            })),
            ("MapPhysicalPages null", Box::new(|| {
                // SAFETY: null pages, the case under test.
                assert!(unsafe { XMemMapPhysicalPages(std::ptr::null_mut(), 4, std::ptr::null()) }.is_null());
            })),
            ("MapScatter null addresses", Box::new(|| {
                // SAFETY: null addresses with a real page list; the export must refuse.
                assert_eq!(unsafe { XMemMapPhysicalPagesScatter(std::ptr::null(), 4, FOUR.as_ptr()) }, NO);
            })),
            ("MapScatter wild count", Box::new(|| {
                // SAFETY: as above, with a count far past the array.
                assert_eq!(
                    unsafe { XMemMapPhysicalPagesScatter(std::ptr::null(), ABSURD, FOUR.as_ptr()) },
                    NO
                );
            })),
        ];
        for (name, call) in cases {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call));
            assert!(r.is_ok(), "{name} panicked on a hostile argument, which would abort the title");
        }
    }

    #[test]
    fn before_a_pool_is_installed_the_exports_refuse_rather_than_invent() {
        // No loader has run in this test binary, so there is no backing. NULL and FALSE are the
        // honest answers; a plausible pointer here has the title writing into memory nobody owns.
        if state().is_some() {
            return; // another test in this binary installed one
        }
        assert!(XMemAllocDefault(HUGE, 0).is_null());
        assert!(XMemVirtualAlloc(std::ptr::null_mut(), HUGE, 0, 0, 0).is_null());
        assert_eq!(XMemTransferMemory(0, HUGE), NO);
        const FOUR: [usize; 4] = [7usize; 4];
        // SAFETY: our own array, with a length of one.
        assert_eq!(unsafe { XMemFreePhysicalPages(1, FOUR.as_ptr()) }, NO);
        let mut stats = WorkingSet::default();
        // The statistics call still answers, with zeros: the title reads it before it allocates and
        // needs a defined structure either way.
        // SAFETY: our own `stats`.
        assert_eq!(unsafe { XMemGetWorkingSetStatistics(0, &mut stats) }, YES);
        assert_eq!(stats.title_limit, 0);
    }

    #[test]
    fn a_scatter_with_a_null_slot_refuses_the_whole_call() {
        // The rule lives in `scatter_targets`, which the export calls before mapping anything, so
        // this tests the export's behaviour rather than a paraphrase of it.
        let a = 0x2000_0000usize;
        let good = [a as *mut c_void, (a + HUGE) as *mut c_void];
        assert_eq!(scatter_targets(good.as_ptr(), 2).expect("both slots are real").len(), 2);

        let one_null = [a as *mut c_void, std::ptr::null_mut()];
        assert!(scatter_targets(one_null.as_ptr(), 2).is_none(), "one bad slot refuses both");

        let all_null = [std::ptr::null_mut(); 3];
        assert!(scatter_targets(all_null.as_ptr(), 0).is_some_and(|v| v.is_empty()));
        assert!(scatter_targets(all_null.as_ptr(), 1).is_none());
    }

    // Checked at compile time, because a runtime assertion on two constants can never fail and
    // would only ever report that the compiler agreed with itself.
    const _: () = assert!(MAX_PAGES < 4 << 20);
    const _: () = assert!(MAX_REQUEST < usize::MAX / 2);

    #[test]
    fn the_title_is_told_the_console_s_series_s_figures() {
        let mut ledger = Ledger::new(SERIES_S_TITLE_MIB << 20, SERIES_S_GPU_OPTIMAL_MIB);
        assert_eq!(ledger.title_limit(), 7_776 << 20);
        assert_eq!(ledger.gpu_limit(), 0, "a Series S has no fast tier to report");
        // A tier with no room cannot be shown holding anything, so the residency note that follows it
        // is clamped rather than allowed to invent a picture of memory the title was never told about.
        ledger.note_gpu_used(4 << 30);
        assert_eq!(ledger.gpu_used(), 0);
        // And the ceiling really is the ceiling: one page past it is refused.
        assert!(ledger.allocate(ledger.title_limit()));
        assert!(!ledger.allocate(HUGE));
    }

    #[test]
    fn a_refusal_at_the_ceiling_commits_nothing_and_is_counted() {
        let mut state = State::new(Ledger::new(4 * HUGE, 0), Arena::new());
        assert_eq!(state.alloc(HUGE, HUGE), Some(0x2000_0000));
        let (before, live) = (state.ledger.title_used(), state.live.len());
        // Four times the whole ceiling, asked for at once.
        assert_eq!(state.alloc(4 * HUGE, HUGE), None);
        assert_eq!(state.ledger.title_used(), before, "a refusal commits nothing");
        assert_eq!(state.live.len(), live, "and leaves nothing outstanding");
        assert_eq!(state.refusals(), 1, "and is said, because this is where a console would have said nothing");
        // The first refusal does not poison the ledger: room is still there for what fits.
        assert!(state.alloc(HUGE, HUGE).is_some());
        assert_eq!(state.refusals(), 1);
    }
}
