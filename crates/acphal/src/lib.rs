//! `AcpHal.dll` — the audio processor's heap, and the address space the title uses to name the buffers
//! in it.
//!
//! # The odd thing about these addresses
//!
//! `ApuMapVirtualAddress` returns a **`u32`**. The title's audio buffers live in ordinary 64-bit host
//! memory, but the coprocessor names them with 32-bit numbers, so there has to be a space that is neither
//! the host's address space nor a window into it: a numbering, handed out by an allocator, kept
//! consistent with real pointers by us. Every audio buffer the title creates passes through this file
//! twice — once to get the number, once to get the pointer back — and a mismatch is not an error, it is
//! the coprocessor reading the wrong memory.
//!
//! Zero means "none". The numbering starts above it, at `0x10000`, because a title that fails to map and
//! gets zero back has to be able to tell that from a real address.
//!
//! # Where this differs from the implementation this title runs under today, and why
//!
//! The sizes passed to `ApuCreateHeap` are **enforced**. That implementation notes them and does not
//! enforce them, which is fine when the audio heap is memory nobody is counting. It is not fine here:
//! this layer reports a working set to the title through `xmem`, and a title that believes it has a
//! 12 MB audio heap and silently gets 400 MB is being told a number that is not true. So the declared
//! size is the limit, a request past it is refused, and the refusal is logged with what was asked for and
//! what was left — which is also how we learn on the first run what the title actually wants.
//!
//! # The two directions, and why both need a map
//!
//! `ApuAlloc` hands back a host pointer *and* its number, so the forward direction is remembered at
//! allocation. But `ApuMapVirtualAddress` can be called on any pointer the title holds, including one it
//! computed by adding an offset to a block it was given — so the host→number direction has to answer for
//! interior addresses too, not just block starts. And `ApuMapApuAddress` has to answer for interior
//! numbers. Both are done by range lookup, and both return "none" outside the heap rather than guessing.
//!
//! # The rule
//!
//! Nothing here may panic; the caller is Windows. Every path returns an `HRESULT` or a null, and a bad
//! pointer to `ApuFree` — which returns nothing, so there is no way to tell the title — is logged once
//! instead of being silently ignored or crashing.

// The names are the API's, spelled as the title's import table spells them.
#![allow(non_snake_case)]

use core::ffi::c_void;
use std::alloc::Layout;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// A Windows `HRESULT`.
pub type HResult = i32;

const S_OK: HResult = 0;
const E_FAIL: HResult = 0x8000_4005_u32 as i32;
const E_INVALIDARG: HResult = 0x8007_0057_u32 as i32;
const E_OUTOFMEMORY: HResult = 0x8007_000E_u32 as i32;
/// What the console returns when the heap is created twice. A title reads this as "someone already did
/// it" and carries on; it is not a failure.
const ALREADY_ALLOCATED: HResult = 0x8ACA_0001_u32 as i32;

/// Device addresses start above zero, because zero means "none" to a title.
const APU_BASE: u32 = 0x0001_0000;
/// The top of the numbering, one past the last usable address.
const APU_END: u32 = u32::MAX;

/// One block the title holds: its host memory, and the numbers that name it.
struct Block {
    /// Host address of the block's first byte.
    host: usize,
    /// The allocation's true size, which is what gets given back to the allocator.
    layout: Layout,
    /// The device address of the block's first byte.
    apu: u32,
    /// One past the last device address of the block.
    end: u32,
}

/// The heap: free device ranges, the blocks in both directions, and the budget the title declared.
struct Heap {
    /// Free device ranges, keyed by start and valued by the end, one past the last usable address.
    free: BTreeMap<u32, u32>,
    /// By host address, for `ApuMapVirtualAddress` and `ApuFree`.
    by_host: BTreeMap<usize, Block>,
    /// By device address, for `ApuMapApuAddress`.
    by_apu: BTreeMap<u32, usize>,
    created: bool,
    /// The bytes the title declared at `ApuCreateHeap`, both parts together.
    limit: u32,
    used: u32,
    /// The high-water mark, logged so the first run says what the title really wanted.
    peak: u32,
}

impl Heap {
    const fn new() -> Heap {
        Heap {
            free: BTreeMap::new(),
            by_host: BTreeMap::new(),
            by_apu: BTreeMap::new(),
            created: false,
            limit: 0,
            used: 0,
            peak: 0,
        }
    }

    /// First fit, aligning inside the range that fits.
    fn take(&mut self, size: u32, align: u32) -> Option<u32> {
        let (start, end, apu) = self.free.iter().find_map(|(&start, &end)| {
            let apu = start.checked_next_multiple_of(align.max(1))?;
            (apu.checked_add(size)? <= end).then_some((start, end, apu))
        })?;
        self.free.remove(&start);
        if start < apu {
            self.free.insert(start, apu);
        }
        if apu + size < end {
            self.free.insert(apu + size, end);
        }
        self.used += size;
        self.peak = self.peak.max(self.used);
        Some(apu)
    }

    /// Give back a range the title was given, joining with whatever touches it on either side.
    ///
    /// Coalescing is not a refinement: without it the heap fragments into a hundred small ranges and a
    /// title asking for one large buffer is refused while holding enough free bytes to satisfy it.
    ///
    /// The byte count comes off by the **requested** extent, not the joined one. Joining swallows the
    /// alignment hole that `take` left in front of the block, and that hole was never counted as used —
    /// subtracting the joined span would under-count on every aligned allocation and drift the budget
    /// open until the limit stopped meaning anything.
    fn release(&mut self, at: u32, end: u32) {
        let mut start = at;
        let mut stop = end;
        if let Some((&before, &before_end)) = self.free.range(..start).next_back()
            && before_end == start
        {
            self.free.remove(&before);
            start = before;
        }
        if let Some(after_end) = self.free.remove(&stop) {
            stop = after_end;
        }
        self.free.insert(start, stop);
        self.used = self.used.saturating_sub(end - at);
    }
}

static HEAP: Mutex<Heap> = Mutex::new(Heap::new());

/// Lock the heap. A poisoned lock is taken as it is: the heap's own consistency is more useful than a
/// panic, which could not unwind through the caller anyway.
fn heap() -> MutexGuard<'static, Heap> {
    HEAP.lock().unwrap_or_else(|p| p.into_inner())
}

/// `ApuCreateHeap(cached, non_cached)`, called once before any audio allocation.
///
/// The two sizes are the console's split between memory the coprocessor caches and memory it does not.
/// They are kept as one budget here, because what matters to us is the total the title believes it has.
///
/// # Safety
///
/// `this` exists only to keep the method-call shape; nothing is read from it.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn ApuCreateHeap(cached: u32, non_cached: u32) -> HResult {
    if cached == 0 {
        return E_INVALIDARG;
    }
    let mut heap = heap();
    if heap.created {
        // Not a failure: the title's own initialisation may run twice on a restart, and the console says
        // the same thing here.
        return ALREADY_ALLOCATED;
    }
    heap.created = true;
    heap.limit = cached.saturating_add(non_cached);
    heap.used = 0;
    heap.peak = 0;
    heap.free.insert(APU_BASE, APU_END);
    drop(heap);
    println!(
        "acphal: audio heap declared {} MB cached + {} MB uncached",
        cached >> 20,
        non_cached >> 20
    );
    S_OK
}

/// One allocation out of the audio heap: a host pointer and the number that names it.
///
/// This is the only path that moves the byte counter, which is the point — the title's buffers and the
/// shape contexts are the same memory from our side, and a limit that applied to one and not the other
/// would not be a limit.
fn allocate(size: u32, align: u32) -> Result<(*mut c_void, u32), HResult> {
    let Ok(layout) = Layout::from_size_align(size as usize, align as usize) else {
        return Err(E_INVALIDARG);
    };
    let mut heap = heap();
    if !heap.created {
        // The console would have faulted; a refusal is the same outcome with a log line.
        drop(heap);
        say("allocation before ApuCreateHeap");
        return Err(E_FAIL);
    }
    if heap.used + size > heap.limit {
        let (asked, left, limit) = (size, heap.limit - heap.used, heap.limit);
        drop(heap);
        say(&format!(
            "{asked} bytes refused, {left} left of the declared {} MB — the title asked for more audio memory than it declared",
            limit >> 20
        ));
        return Err(E_OUTOFMEMORY);
    }
    // Reserve the number first: if the host allocation fails, the range is given straight back and the
    // heap is as it was.
    let Some(at) = heap.take(size, align) else {
        return Err(E_OUTOFMEMORY);
    };
    // SAFETY: the layout has a non-zero size, built above from a checked size and power-of-two align.
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        heap.release(at, at + size);
        return Err(E_OUTOFMEMORY);
    }
    let end = at + size;
    heap.by_host.insert(
        ptr as usize,
        Block {
            host: ptr as usize,
            layout,
            apu: at,
            end,
        },
    );
    heap.by_apu.insert(at, ptr as usize);
    let peak = heap.peak;
    drop(heap);
    // The big ones are the title's audio memory sitting in our address space, which is a fact the memory
    // accounting has to know about.
    if size >= 8 << 20 {
        say(&format!(
            "{} MB for the title's audio at {ptr:p}, device address {at:#x} (peak {} MB)",
            size >> 20,
            peak >> 20
        ));
    }
    Ok((ptr.cast(), at))
}

/// `ApuAlloc(out_host, out_apu, size, align, flags)`.
///
/// Both outputs are written on success and neither on failure: a title that reads the number after a
/// refusal must not find one that looks allocated.
///
/// The memory is host memory, zeroed, allocated with the alignment the title asked for — the
/// coprocessor's DMA-style requirements are the reason the alignment is checked rather than rounded.
///
/// # Safety
///
/// `out_host` and `out_apu` must be room for one pointer and one `u32`, or null.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn ApuAlloc(
    out: *mut *mut c_void,
    apu: *mut u32,
    size: u32,
    align: u32,
    _flags: u32,
) -> HResult {
    if out.is_null() || size == 0 || align < 4 || !align.is_power_of_two() {
        return E_INVALIDARG;
    }
    // The reason comes back with the failure: running out of the declared heap and being asked before
    // the heap exists are different problems in the log and different bugs to fix.
    let (ptr, at) = match allocate(size, align) {
        Ok(block) => block,
        Err(hr) => {
            // Neither output is written on failure: a title that reads the number after a refusal must
            // not find one that looks allocated.
            return hr;
        }
    };
    // SAFETY: `out` checked non-null above; `apu` is optional and only written when present.
    unsafe {
        out.write(ptr);
        if !apu.is_null() {
            apu.write(at);
        }
    }
    S_OK
}

/// `ApuFree(ptr)`.
///
/// It returns nothing, so a pointer that is not ours can only be reported. It is reported **once** rather
/// than per call: a title that frees something twice in a loop would otherwise bury every other line in
/// the log, and one line is enough to find the call site.
///
/// # Safety
///
/// `ptr` must be a pointer this file handed out and freed at most once, or null.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn ApuFree(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    let mut heap = heap();
    let Some(block) = heap.by_host.remove(&(ptr as usize)) else {
        drop(heap);
        say(&format!("free of {ptr:p}, which is not the audio heap's"));
        return;
    };
    heap.by_apu.remove(&block.apu);
    heap.release(block.apu, block.end);
    drop(heap);
    // SAFETY: allocated by `ApuAlloc` with this exact layout, and removed from the map above so it
    // cannot be freed twice.
    unsafe { std::alloc::dealloc(ptr.cast(), block.layout) };
}

/// `ApuMapVirtualAddress(ptr)` — the device address of any byte of a block, zero elsewhere.
///
/// Interior addresses matter: the title keeps a block's pointer and hands the coprocessor pointers into
/// it. A lookup that only recognised block starts would return zero for the second buffer of a pair, and
/// the coprocessor would be told "no such address" about memory that is plainly allocated.
///
/// # Safety
///
/// `ptr` may be anything, including null; nothing is read through it.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn ApuMapVirtualAddress(ptr: *const c_void) -> u32 {
    let heap = heap();
    // The greatest block start at or below `ptr`, then a containment test. Blocks cannot overlap because
    // each is one host allocation, so at most one can contain the address.
    // The range lookup only returns a block whose start is at or below `ptr`, so the subtraction below
    // cannot wrap; null falls out of the `_` arm because no block starts above zero and at or below it.
    match heap.by_host.range(..=ptr as usize).next_back() {
        // The bound is the device extent, not the host one. The host allocation is rounded up to the
        // alignment and the tail is padding with no device address, so a pointer into it has to answer
        // "not in the heap" rather than hand back a number that belongs to whoever came next.
        Some((_, block))
            if (ptr as usize - block.host) < (block.end - block.apu) as usize =>
        {
            block.apu + (ptr as usize - block.host) as u32
        }
        _ => 0,
    }
}

/// `ApuMapApuAddress(apu)` — the host address of a device address, null outside the heap.
///
/// # Safety
///
/// Reads no memory; the returned pointer is valid only while the block it belongs to is alive, which is
/// the title's responsibility in both directions.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn ApuMapApuAddress(apu: u32) -> *mut c_void {
    let heap = heap();
    let Some((&start, &host)) = heap.by_apu.range(..=apu).next_back() else {
        return std::ptr::null_mut();
    };
    let Some(block) = heap.by_host.get(&host) else {
        return std::ptr::null_mut();
    };
    if apu < block.end {
        (host + (apu - start) as usize) as *mut c_void
    } else {
        std::ptr::null_mut()
    }
}

/// `ApuIsVirtualAddressValid(ptr, align)` — is this in the heap, and aligned as asked.
///
/// The alignment is checked against the **device** address, not the host one. That is the question the
/// coprocessor cares about: it is the device address that has to satisfy its own constraints, and the two
/// spaces have no reason to agree on alignment.
///
/// # Safety
///
/// `ptr` may be anything; nothing is read through it.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn ApuIsVirtualAddressValid(ptr: *const c_void, align: u32) -> bool {
    let apu = unsafe { ApuMapVirtualAddress(ptr) };
    apu != 0 && (align == 0 || apu.is_multiple_of(align))
}

// The coprocessor interface object.

/// Commands the title submits. Only the three the interface itself defines are named; the rest are audio
/// units whose commands we acknowledge without carrying out, and log by number the first time we see one.
const LOAD_FLOWGRAPH: u32 = 1;
const REGISTER_MESSAGES: u32 = 2;
const UNREGISTER_MESSAGES: u32 = 3;

/// Message kinds, used both as the bits a title registers for and as the `kind` of a queued message.
const FLOWGRAPH_COMPLETED: u32 = 0x02;
const COMMAND_COMPLETED: u32 = 0x10;
const DISCONNECTED: u32 = 0x80;

/// Audio frames per second, for the frame number a completion carries: 128-sample frames at 48 kHz.
const FRAMES_PER_SECOND: u64 = 375;

/// Queue depth before `connect` says otherwise, so a title that submits before connecting sees its
/// messages rather than a black hole. A capacity of zero is what an un-`connect`ed object would otherwise
/// mean, and "nothing you submitted ever appears" is the hardest kind of failure to diagnose from a log.
const DEFAULT_CAPACITY: usize = 32;

/// One message in the queue the title drains with `pop_message`.
///
/// Packed: the title reads it field by field, and the 28-byte size is what it allocates room for.
#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct Message {
    pub kind: u32,
    /// Messages lost to a full queue since the last one that fitted.
    pub dropped: u32,
    /// Microseconds since the object was created.
    pub usec: u32,
    pub data: [u8; 16],
}

const _: () = assert!(std::mem::size_of::<Message>() == 28);

/// Per-object state: what the title registered, and what is waiting for it.
struct State {
    connected: bool,
    /// The message kinds the title asked to receive. A message of an unregistered kind is not queued at
    /// all — that is the whole of the registration protocol, and queueing anyway would deliver messages
    /// the title has no buffer semantics for.
    mask: u32,
    messages: std::collections::VecDeque<Message>,
    capacity: usize,
    dropped: u32,
    since: std::time::Instant,
}

impl State {
    fn new() -> State {
        State {
            connected: false,
            mask: 0,
            messages: std::collections::VecDeque::new(),
            capacity: DEFAULT_CAPACITY,
            dropped: 0,
            since: std::time::Instant::now(),
        }
    }

    /// The audio frame the clock is at now. The title uses this to place a completion in its own
    /// timeline, so it has to move; a completion that always says frame 0 tells the title audio stopped.
    fn frame(&self) -> u32 {
        (self.since.elapsed().as_micros() as u64 * FRAMES_PER_SECOND / 1_000_000) as u32
    }

    /// Queue a registered message. A full queue drops it and counts it, and the count rides on the next
    /// message that fits — which is how the title learns it fell behind without a channel of its own.
    fn post(&mut self, kind: u32, data: &[u8]) {
        if self.mask & kind == 0 {
            return;
        }
        if self.messages.len() >= self.capacity {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        let mut message = Message {
            kind,
            dropped: std::mem::take(&mut self.dropped),
            usec: self.since.elapsed().as_micros() as u32,
            data: [0; 16],
        };
        let room = data.len().min(16);
        message.data[..room].copy_from_slice(&data[..room]);
        self.messages.push_back(message);
    }
}

/// The object: its method table, then its state. The table is first because that is where the title
/// expects a pointer to one, and it is a reference to a `static` so the object owns no table memory.
#[repr(C)]
pub struct Acp {
    vtable: &'static AcpMethods,
    state: Mutex<State>,
}

/// The five methods and the release, in the order the console's table has them.
///
/// `Copy`, so a caller can take the table out of an object once into locals instead of reaching through
/// the pointer at every call — which is also how the tests below read it.
#[repr(C)]
#[derive(Clone, Copy)]
struct AcpMethods {
    connect: unsafe extern "system" fn(*mut Acp, u32, u32) -> HResult,
    disconnect: unsafe extern "system" fn(*mut Acp) -> HResult,
    submit: unsafe extern "system" fn(*mut Acp, u32, u64, u32, *const c_void, u32) -> HResult,
    pop_message: unsafe extern "system" fn(*mut Acp, *mut Message) -> bool,
    message_count: unsafe extern "system" fn(*mut Acp) -> u32,
    release: unsafe extern "system" fn(*mut Acp),
}

// SAFETY: the table is a `static` of function pointers, and `Acp`'s state is a `Mutex`.
unsafe impl Send for Acp {}
unsafe impl Sync for Acp {}

static ACP_METHODS: AcpMethods = AcpMethods {
    connect,
    disconnect,
    submit,
    pop_message,
    message_count,
    release,
};

/// Lock an object's state.
///
/// # Safety
///
/// `this` must be an object `AcpHalCreate` made and not yet released.
unsafe fn state(this: *mut Acp) -> MutexGuard<'static, State> {
    // SAFETY: the contract of this function.
    unsafe { (*this).state.lock().unwrap_or_else(|p| p.into_inner()) }
}

/// # Safety
///
/// `this` must be live.
unsafe extern "system" fn connect(this: *mut Acp, commands: u32, messages: u32) -> HResult {
    if commands == 0 {
        // The queue depth is the caller's promise about how many commands it can have in flight; zero
        // means it did not fill the field in.
        return E_INVALIDARG;
    }
    let mut state = unsafe { state(this) };
    state.connected = true;
    if messages != 0 {
        state.capacity = messages as usize;
    }
    S_OK
}

/// # Safety
///
/// `this` must be live.
unsafe extern "system" fn disconnect(this: *mut Acp) -> HResult {
    let mut state = unsafe { state(this) };
    if !state.connected {
        return E_FAIL;
    }
    state.post(DISCONNECTED, &[]);
    state.connected = false;
    S_OK
}

/// A command is finished **when it arrives**: registrations take effect, a flowgraph completes
/// unprocessed, a command with an id is acknowledged with its id echoed back, and the notification word
/// the title spins on is set.
///
/// The notification word is the part that decides whether the title runs or hangs. It is a **device**
/// address, so it has to be translated through this file's own map before it can be written, and it is
/// written volatilely because the title is reading it from another thread in a loop. A completion message
/// alone does not release that spin.
///
/// What is not done is the audio itself: context updates and the shape units' commands are acknowledged,
/// not carried out, exactly as the DSP's transforms are not computed. Each command number is logged the
/// first time it appears, so the first run says which audio commands a title actually sends — that is the
/// list a real implementation would start from.
///
/// # Safety
///
/// `this` must be live, and `data` must be null or the command's own block.
unsafe extern "system" fn submit(
    this: *mut Acp,
    command: u32,
    id: u64,
    _frame: u32,
    data: *const c_void,
    notification: u32,
) -> HResult {
    static SEEN: AtomicU64 = AtomicU64::new(0);
    if command < 64
        && SEEN
            .fetch_or(1 << command, Ordering::Relaxed)
            & (1 << command)
            == 0
    {
        println!("acphal: command {command} ({})", describe(command));
    }
    // The command's data begins with plain u32 fields; reading them unaligned is what the layout asks for.
    let word = |at: usize| -> Option<u32> {
        // SAFETY: the contract says `data` is null or the command's own block.
        (!data.is_null()).then(|| unsafe { data.cast::<u32>().add(at).read_unaligned() })
    };
    let mut state = unsafe { state(this) };
    match command {
        REGISTER_MESSAGES => state.mask |= word(0).unwrap_or(0),
        UNREGISTER_MESSAGES => state.mask &= !word(0).unwrap_or(0),
        LOAD_FLOWGRAPH => {
            let flowgraph = word(1).unwrap_or(0);
            state.post(FLOWGRAPH_COMPLETED, &flowgraph.to_le_bytes());
        }
        _ => {}
    }
    if id != 0 {
        // The payload is the console's: the command, the id the title will match on, and where the audio
        // clock was. Dropping the id would leave the title waiting for a completion it cannot attribute.
        let mut done = [0u8; 16];
        done[..4].copy_from_slice(&command.to_le_bytes());
        done[4..12].copy_from_slice(&id.to_le_bytes());
        done[12..].copy_from_slice(&state.frame().to_le_bytes());
        state.post(COMMAND_COMPLETED, &done);
    }
    if notification != 0 {
        drop(state);
        // SAFETY: a u32 inside a heap block, which the title reads from its own thread.
        // SAFETY: `as_mut` on a pointer we are told is a u32 in a heap block.
        if let Some(word) = unsafe { ApuMapApuAddress(notification).cast::<u32>().as_mut() } {
            unsafe { std::ptr::write_volatile(word, 1) };
        } else {
            say(&format!(
                "command {command} asked for a notification at device address {notification:#x}, which is not in the audio heap"
            ));
        }
    }
    S_OK
}

/// # Safety
///
/// `this` must be live; `out` must be null or room for one message.
unsafe extern "system" fn pop_message(this: *mut Acp, out: *mut Message) -> bool {
    let Some(message) = unsafe { state(this) }.messages.pop_front() else {
        return false;
    };
    if !out.is_null() {
        // SAFETY: the title passes room for one message; packed, so written whole.
        unsafe { out.write_unaligned(message) };
    }
    true
}

/// # Safety
///
/// `this` must be live.
unsafe extern "system" fn message_count(this: *mut Acp) -> u32 {
    unsafe { state(this) }.messages.len() as u32
}

/// # Safety
///
/// `this` must be an object `AcpHalCreate` made, released once, and not used afterwards.
unsafe extern "system" fn release(this: *mut Acp) {
    // SAFETY: made by `AcpHalCreate` with `Box::into_raw` and released once.
    drop(unsafe { Box::from_raw(this) });
}

/// What a command number means, for the log line that appears once per kind.
fn describe(command: u32) -> &'static str {
    match command {
        LOAD_FLOWGRAPH => "load flowgraph, acknowledged, not processed",
        REGISTER_MESSAGES => "register message kinds",
        UNREGISTER_MESSAGES => "unregister message kinds",
        _ => "acknowledged, not carried out",
    }
}

/// `AcpHalCreate(out)` — the object the title submits audio commands through.
///
/// One object per call, released through the table. Nothing about it is global, which is deliberate: the
/// heap is a process-wide singleton because the console's is, while a connection to the coprocessor is
/// per-user and titles open and close them.
///
/// # Safety
///
/// `out` must be room for one pointer, or null.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn AcpHalCreate(out: *mut *mut Acp) -> HResult {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null above.
    unsafe {
        out.write(Box::into_raw(Box::new(Acp {
            vtable: &ACP_METHODS,
            state: Mutex::new(State::new()),
        })))
    };
    S_OK
}

/// The six shape-context arrays the title asks for in one call.
///
/// A "shape" is one stage of the audio graph — rate conversion, EQ and compression, filter and volume,
/// DMA, XMA, PCM — and the title says how many contexts of each it needs. It writes the counts, we fill
/// the arrays and their device addresses.
///
/// `packed`, and read and written a field at a time through `addr_of`, for the usual reason: a field of a
/// packed structure cannot be borrowed, and taking a `&mut` to make the code readable is what the compiler
/// rejects here rather than something the reader can be talked into.
#[repr(C, packed)]
pub struct ShapeContexts {
    pub counts: [u32; 6],
    pub arrays: [*mut c_void; 6],
    pub apu: [u32; 6],
}

const _: () = assert!(std::mem::size_of::<ShapeContexts>() == 96);

/// Bytes per context, in the six kinds' order.
///
/// Three of these are what the implementation this title runs under today measured and cleared; the other
/// three are upper bounds for shapes nobody has seen a title use yet. They are written here as a constant
/// rather than derived because there is nothing to derive them from — the honest statement is that a
/// context is at most this big, and if one ever is bigger, the title is refused with a log line naming the
/// kind rather than corrupting its neighbour.
const CONTEXT_BYTES: [usize; 6] = [32, 256, 256, 16, 64, 256];
/// Named, because a refusal that says "kind 4" tells the reader nothing.
const SHAPE_KINDS: [&str; 6] = [
    "rate conversion",
    "eq/compression",
    "filter/volume",
    "dma",
    "xma",
    "pcm",
];

/// What we handed out, so `AcpHalReleaseShapeContexts` can give it back.
///
/// Held as integers rather than pointers: a `static` needs `Sync`, and a raw pointer is not. The addresses
/// are what identify the memory anyway, and `ApuFree` is told the same numbers it handed out.
static CONTEXTS: Mutex<Option<[usize; 6]>> = Mutex::new(None);

/// `AcpHalAllocateShapeContexts(contexts)` — the title's counts in, our arrays and their device addresses
/// out.
///
/// The arrays come out of the audio heap, so they are counted against the declared budget like any other
/// allocation. That is the difference this layer makes deliberately: a title asking for a million
/// compression contexts gets refused with the kind named, instead of quietly taking memory that the
/// working set we report through `xmem` does not know about.
///
/// If any kind fails, the ones already taken are given back before returning, so a refusal leaves the
/// heap exactly as it was found.
///
/// # Safety
///
/// `contexts` must be the title's 96 bytes, writable.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn AcpHalAllocateShapeContexts(contexts: *mut ShapeContexts) -> HResult {
    if contexts.is_null() {
        return E_INVALIDARG;
    }
    let mut held = CONTEXTS.lock().unwrap_or_else(|p| p.into_inner());
    if held.is_some() {
        // The console has one set of contexts. A second call means the first was not released, which is
        // the title's bookkeeping, and handing out a second set would leak the first silently.
        drop(held);
        say("shape contexts asked for twice without a release");
        return E_FAIL;
    }
    // SAFETY: `contexts` checked non-null; a packed field is copied out rather than borrowed.
    let counts = unsafe { std::ptr::addr_of!((*contexts).counts).read_unaligned() };
    let mut arrays: [*mut c_void; 6] = [std::ptr::null_mut(); 6];
    let mut addresses = [0u32; 6];
    for i in 0..6 {
        if counts[i] == 0 {
            continue;
        }
        let bytes = match u32::try_from(counts[i] as u64 * CONTEXT_BYTES[i] as u64) {
            Ok(b) if b != 0 => b,
            _ => {
                // More contexts than a 32-bit size can hold is not a request we can honour, and
                // wrapping it would hand the title a small array for a large count.
                drop(held);
                say(&format!(
                    "{} contexts of {} asked for, which does not fit a 32-bit size",
                    counts[i], SHAPE_KINDS[i]
                ));
                free_all(&arrays);
                return E_INVALIDARG;
            }
        };
        match allocate(bytes, 256) {
            Ok((ptr, at)) => {
                arrays[i] = ptr;
                addresses[i] = at;
            }
            Err(hr) => {
                drop(held);
                say(&format!(
                    "{} bytes of {} contexts refused ({bytes} for {} of them)",
                    SHAPE_KINDS[i], counts[i], SHAPE_KINDS[i]
                ));
                free_all(&arrays);
                return hr;
            }
        }
    }
    // SAFETY: `contexts` checked non-null; packed fields are written whole, not borrowed.
    unsafe {
        std::ptr::addr_of_mut!((*contexts).arrays).write_unaligned(arrays);
        std::ptr::addr_of_mut!((*contexts).apu).write_unaligned(addresses);
    }
    *held = Some(arrays.map(|p| p as usize));
    S_OK
}

/// `AcpHalReleaseShapeContexts()` — give every array back to the audio heap.
///
/// There is no argument to say which set, so there is one set: releasing without having allocated is
/// reported as a failure rather than treated as a no-op, because the two look identical from here and only
/// one of them means the title's bookkeeping is right.
///
/// # Safety
///
/// Takes no arguments. It must not race with a title still using the arrays it releases, which is the
/// title's ordering to get right.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn AcpHalReleaseShapeContexts() -> HResult {
    let Some(arrays) = CONTEXTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()
    else {
        return E_FAIL;
    };
    free_all(&arrays.map(|p| p as *mut c_void));
    S_OK
}

/// Give back the arrays of a set, tolerating zeros for the kinds that were not asked for.
fn free_all(arrays: &[*mut c_void; 6]) {
    for &ptr in arrays {
        if !ptr.is_null() {
            // SAFETY: each pointer came from `allocate` in this call chain and is freed once — the set is
            // dropped from `CONTEXTS` before this runs, so no other path can free it too.
            unsafe { ApuFree(ptr) };
        }
    }
}

/// How many shape-context arrays are held. For the tests.
pub fn contexts_held() -> bool {
    CONTEXTS.lock().unwrap_or_else(|p| p.into_inner()).is_some()
}

/// Bytes of the declared heap in use. For the memory line, and for the tests.
pub fn resident_bytes() -> u32 {
    heap().used
}

/// The high-water mark since the heap was created.
pub fn peak_bytes() -> u32 {
    heap().peak
}

static SPOKE: AtomicU32 = AtomicU32::new(0);

/// One line per distinct message, and at most a few, so a misbehaving title cannot fill the log.
fn say(what: &str) {
    if SPOKE.fetch_add(1, Ordering::Relaxed) > 32 {
        return;
    }
    println!("acphal: {what}");
}

/// Reset the heap, and hold the turn. Test-only: a real process creates the heap once and never tears it
/// down, and there is no import that would ask us to.
///
/// The returned guard is the point as much as the reset is. There is one heap per process because the API
/// has no handle to hang a second one on, so the tests share it: without a turn, one test's reset empties
/// the map under another's allocation and four of them fail with numbers that have nothing to do with
/// what they asked for. That is precisely how a shared-singleton bug presents from the inside, so the
/// guard is taken in the same call that clears the state — a test cannot do the one without the other.
#[cfg(test)]
fn reset(limit: u32) -> MutexGuard<'static, ()> {
    let turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
    let mut heap = heap();
    *heap = Heap::new();
    heap.created = true;
    heap.limit = limit;
    heap.free.insert(APU_BASE, APU_END);
    turn
}

/// Held for the duration of a test; see `reset`.
#[cfg(test)]
static TURN: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn alloc(size: u32, align: u32) -> (*mut c_void, u32) {
        let mut p: *mut c_void = std::ptr::null_mut();
        let mut apu = 0u32;
        // SAFETY: our own slots.
        let hr = unsafe { ApuAlloc(&mut p, &mut apu, size, align, 0) };
        assert_eq!(hr, S_OK);
        (p, apu)
    }

    #[test]
    fn the_heap_is_declared_once_and_a_second_declaration_is_not_a_failure() {
        let _turn = reset(64 << 20);
        // SAFETY: no pointers involved.
        assert_eq!(unsafe { ApuCreateHeap(0, 0) }, E_INVALIDARG);
        assert_eq!(unsafe { ApuCreateHeap(1 << 20, 0) }, ALREADY_ALLOCATED);
    }

    #[test]
    fn an_allocation_comes_back_as_a_pointer_and_a_number_that_find_each_other() {
        let _turn = reset(64 << 20);
        let (p, apu) = alloc(4096, 16);
        assert!(!p.is_null());
        assert_ne!(apu, 0, "zero would read to the title as \"no address\"");
        // SAFETY: our own pointer and the number it was given.
        assert_eq!(unsafe { ApuMapVirtualAddress(p) }, apu);
        // SAFETY: as above.
        assert_eq!(unsafe { ApuMapApuAddress(apu) }, p);
    }

    #[test]
    fn addresses_inside_a_block_map_in_both_directions() {
        let _turn = reset(64 << 20);
        let (p, apu) = alloc(8192, 16);
        // The title hands the coprocessor pointers into a block, not just its start.
        for offset in [1u32, 64, 4096, 8191] {
            // SAFETY: inside the block we just allocated.
            let host = unsafe { p.cast::<u8>().add(offset as usize) };
            // SAFETY: as above.
            assert_eq!(
                unsafe { ApuMapVirtualAddress(host.cast()) },
                apu + offset,
                "offset {offset}"
            );
            // SAFETY: as above.
            assert_eq!(
                unsafe { ApuMapApuAddress(apu + offset) },
                host.cast::<c_void>(),
                "number {offset}"
            );
        }
        // One past the end is outside, in both directions.
        // SAFETY: one past the block, which is never read.
        let past = unsafe { p.cast::<u8>().add(8192) };
        // SAFETY: as above.
        assert_eq!(
            unsafe { ApuMapVirtualAddress(past.cast()) },
            0,
            "one past the end is not in the block"
        );
    }

    #[test]
    fn nothing_outside_the_heap_maps_to_anything() {
        let _turn = reset(64 << 20);
        let stack = 0u8;
        // SAFETY: a pointer to our own stack, which is deliberately not the heap's.
        assert_eq!(unsafe { ApuMapVirtualAddress(&stack as *const u8 as *const c_void) }, 0);
        // SAFETY: null is the common case of the same question.
        assert_eq!(unsafe { ApuMapVirtualAddress(std::ptr::null()) }, 0);
        // SAFETY: an address nobody was given.
        assert_eq!(unsafe { ApuMapApuAddress(0) }, std::ptr::null_mut());
        // SAFETY: as above.
        assert_eq!(unsafe { ApuMapApuAddress(0xffff_fff0) }, std::ptr::null_mut());
        // SAFETY: as above.
        assert!(!unsafe { ApuIsVirtualAddressValid(std::ptr::null(), 0) });
    }

    #[test]
    fn the_alignment_question_is_asked_of_the_device_address() {
        let _turn = reset(64 << 20);
        let (p, apu) = alloc(4096, 4096);
        // SAFETY: our own pointer.
        assert!(unsafe { ApuIsVirtualAddressValid(p, 4096) });
        assert_eq!(apu % 4096, 0, "the number is aligned, which is what was asked");
        // One byte in, the number is not aligned any more, and that is the honest answer.
        // SAFETY: inside the block.
        assert!(
            !unsafe { ApuIsVirtualAddressValid(p.cast::<u8>().add(1).cast(), 4096) },
            "one byte in, the device address is no longer aligned"
        );
        // Zero alignment means "any".
        // SAFETY: as above.
        assert!(unsafe { ApuIsVirtualAddressValid(p.cast::<u8>().add(1).cast(), 0) });
    }

    #[test]
    fn a_request_past_the_declared_size_is_refused_and_says_so_with_numbers() {
        let _turn = reset(1 << 20);
        let mut p: *mut c_void = std::ptr::without_provenance_mut(0x1);
        let mut apu = 7u32;
        // SAFETY: our own slots.
        assert_eq!(unsafe { ApuAlloc(&mut p, &mut apu, 2 << 20, 16, 0) }, E_OUTOFMEMORY);
        assert_eq!(
            p,
            std::ptr::without_provenance_mut(0x1),
            "a refusal writes neither output"
        );
        assert_eq!(apu, 7);
        // Exactly the declared size still fits.
        let (_, _) = alloc(1 << 20, 16);
        assert_eq!(resident_bytes(), 1 << 20);
    }

    #[test]
    fn freed_memory_joins_up_so_one_large_request_still_fits() {
        let _turn = reset(64 << 20);
        let (a, _) = alloc(1 << 20, 16);
        let (b, _) = alloc(1 << 20, 16);
        let (c, _) = alloc(1 << 20, 16);
        // Free all three; the middle one is the one that would strand a hole without coalescing.
        // SAFETY: three pointers we were just given.
        unsafe {
            ApuFree(a);
            ApuFree(b);
            ApuFree(c);
        }
        assert_eq!(resident_bytes(), 0, "given back, not just marked");
        // A request bigger than any of them fits only if the ranges joined.
        let mut p: *mut c_void = std::ptr::null_mut();
        // SAFETY: our own slot.
        assert_eq!(
            unsafe { ApuAlloc(&mut p, std::ptr::null_mut(), 3 << 20, 16, 0) },
            S_OK,
            "the freed ranges did not coalesce"
        );
        assert!(!p.is_null());
    }

    #[test]
    fn a_bad_free_is_reported_once_and_harms_nothing() {
        let _turn = reset(64 << 20);
        let (p, apu) = alloc(4096, 16);
        let stack = 0u8;
        // SAFETY: a stack pointer and null, neither of which belongs to the heap.
        unsafe {
            ApuFree(&stack as *const u8 as *mut c_void);
            ApuFree(std::ptr::null_mut());
        }
        // The real block is untouched by that.
        // SAFETY: our own pointer.
        assert_eq!(unsafe { ApuMapVirtualAddress(p) }, apu);
        // SAFETY: our own pointer, freed once.
        unsafe { ApuFree(p) };
        // SAFETY: as above; a second free must not corrupt the heap.
        unsafe { ApuFree(p) };
        assert_eq!(resident_bytes(), 0);
    }

    #[test]
    fn an_allocation_needs_an_alignment_that_means_something() {
        let _turn = reset(64 << 20);
        let mut p: *mut c_void = std::ptr::null_mut();
        // SAFETY: our own slot; each case is a different bad request.
        for (size, align) in [(0u32, 16u32), (4096, 2), (4096, 3), (4096, 0)] {
            assert_eq!(
                unsafe { ApuAlloc(&mut p, std::ptr::null_mut(), size, align, 0) },
                E_INVALIDARG,
                "size {size} align {align}"
            );
        }
        // A null out pointer is the caller's error, not a failed allocation.
        // SAFETY: as above.
        assert_eq!(unsafe { ApuAlloc(std::ptr::null_mut(), std::ptr::null_mut(), 4096, 16, 0) }, E_INVALIDARG);
    }

    #[test]
    fn the_peak_rises_and_stays_up_after_memory_is_given_back() {
        let _turn = reset(64 << 20);
        let (a, _) = alloc(4 << 20, 16);
        assert_eq!(peak_bytes(), 4 << 20);
        // SAFETY: our own pointer.
        unsafe { ApuFree(a) };
        assert_eq!(resident_bytes(), 0);
        assert_eq!(peak_bytes(), 4 << 20, "the peak is what the title needed, not what it holds now");
    }

    #[test]
    fn shape_contexts_come_back_as_arrays_that_map_back_to_their_numbers() {
        let _turn = reset(64 << 20);
        let mut c = ShapeContexts {
            counts: [4, 0, 2, 0, 0, 1],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        // SAFETY: our own structure.
        assert_eq!(unsafe { AcpHalAllocateShapeContexts(&mut c) }, S_OK);
        // The kinds that were asked for have memory; the ones that were not, do not.
        for i in [0usize, 2, 5] {
            // Read the pair out first: these are fields of a packed structure, and `assert_eq!` takes
            // references to both of its arguments.
            let (host, at) = (c.arrays[i], c.apu[i]);
            assert!(!host.is_null(), "{} was asked for", SHAPE_KINDS[i]);
            // SAFETY: our own pointer, from the set we just allocated.
            assert_eq!(unsafe { ApuMapVirtualAddress(host) }, at, "{}", SHAPE_KINDS[i]);
        }
        for i in [1usize, 3, 4] {
            let (host, at) = (c.arrays[i], c.apu[i]);
            assert!(host.is_null(), "{} was not asked for", SHAPE_KINDS[i]);
            assert_eq!(at, 0);
        }
        // 4 rate-conversion contexts at 32 bytes, 2 filter/volume at 256, 1 pcm at 256.
        assert_eq!(resident_bytes(), 4 * 32 + 2 * 256 + 256);
        // Asked for twice, refused — and the first set is still the title's.
        // SAFETY: as above.
        assert_eq!(unsafe { AcpHalAllocateShapeContexts(&mut c) }, E_FAIL);
        assert!(contexts_held());
        // SAFETY: no arguments.
        assert_eq!(unsafe { AcpHalReleaseShapeContexts() }, S_OK);
        assert!(!contexts_held());
        assert_eq!(resident_bytes(), 0, "the arrays went back to the heap, not just out of the way");
        // SAFETY: as above; a second release is reported, not ignored.
        assert_eq!(unsafe { AcpHalReleaseShapeContexts() }, E_FAIL);
        // SAFETY: a null structure.
        assert_eq!(
            unsafe { AcpHalAllocateShapeContexts(std::ptr::null_mut()) },
            E_INVALIDARG
        );
    }

    #[test]
    fn a_shape_request_past_the_declared_heap_is_refused_without_leaving_half_a_set() {
        let _turn = reset(1 << 20);
        let mut c = ShapeContexts {
            counts: [1, 100_000, 0, 0, 0, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        // SAFETY: our own structure.
        assert_eq!(unsafe { AcpHalAllocateShapeContexts(&mut c) }, E_OUTOFMEMORY);
        assert!(!contexts_held(), "a half set must not be held");
        assert_eq!(resident_bytes(), 0, "the kind that fitted was given back too");
        // A count whose byte total will not fit in 32 bits is a bad request, not an out-of-memory one.
        let mut huge = ShapeContexts {
            counts: [0, 0, 0, 0, 0, u32::MAX],
            ..c
        };
        // SAFETY: as above.
        assert_eq!(unsafe { AcpHalAllocateShapeContexts(&mut huge) }, E_INVALIDARG);
        assert_eq!(resident_bytes(), 0);
    }

    /// Open an object, as the title does, and hand back the pointer.
    fn create() -> *mut Acp {
        let mut acp: *mut Acp = std::ptr::null_mut();
        // SAFETY: our own slot.
        assert_eq!(unsafe { AcpHalCreate(&mut acp) }, S_OK);
        assert!(!acp.is_null());
        acp
    }

    #[test]
    fn a_command_completes_with_its_id_echoed_and_the_word_the_title_spins_on_set() {
        let _turn = reset(64 << 20);
        let acp = create();
        // SAFETY: our own object and its table.
        let table = unsafe { *(*acp).vtable };
        // Nothing arrives before the title registers for it.
        // SAFETY: as above.
        assert_eq!(unsafe { (table.message_count)(acp) }, 0);
        // SAFETY: as above.
        assert_eq!(unsafe { (table.connect)(acp, 0, 16) }, E_INVALIDARG, "zero commands in flight is not a queue depth");
        // SAFETY: as above.
        assert_eq!(unsafe { (table.connect)(acp, 8, 16) }, S_OK);

        let mask = COMMAND_COMPLETED;
        // SAFETY: as above; the registration's data is one u32.
        assert_eq!(
            unsafe { (table.submit)(acp, REGISTER_MESSAGES, 0, 0, &mask as *const u32 as *const c_void, 0) },
            S_OK
        );

        // A notification word in the audio heap, which is where the title puts one: it is a device
        // address, and the title spins on it from another thread until we write it.
        let (notify_host, notify_apu) = alloc(16, 16);
        // SAFETY: our own block, zeroed by the allocator.
        assert_eq!(unsafe { *(notify_host as *mut u32) }, 0);

        let command = 9u32;
        let id = 0x0000_0007_0000_0003u64;
        // SAFETY: as above; the notification is the device address of our block.
        assert_eq!(
            unsafe { (table.submit)(acp, command, id, 0, std::ptr::null(), notify_apu) },
            S_OK
        );
        // SAFETY: as above.
        assert_eq!(unsafe { *(notify_host as *mut u32) }, 1, "the spin would never have ended");
        // SAFETY: as above.
        assert_eq!(unsafe { (table.message_count)(acp) }, 1);

        let mut message = Message::default();
        // SAFETY: as above.
        assert!(unsafe { (table.pop_message)(acp, &mut message) });
        let (kind, data) = (message.kind, message.data);
        assert_eq!(kind, COMMAND_COMPLETED);
        // The payload carries the command and the id, or the title cannot attribute the completion.
        assert_eq!(u32::from_le_bytes(data[..4].try_into().unwrap()), command);
        assert_eq!(u64::from_le_bytes(data[4..12].try_into().unwrap()), id);
        // SAFETY: as above; the queue is empty now.
        assert!(!unsafe { (table.pop_message)(acp, std::ptr::null_mut()) });
        // SAFETY: as above.
        unsafe { (table.release)(acp) };
    }

    #[test]
    fn a_queue_that_overflows_reports_what_it_lost_on_the_next_message_that_fits() {
        let _turn = reset(64 << 20);
        let acp = create();
        // SAFETY: our own object and its table.
        let table = unsafe { *(*acp).vtable };
        // SAFETY: as above.
        assert_eq!(unsafe { (table.connect)(acp, 8, 2) }, S_OK, "a queue two deep");
        let mask = COMMAND_COMPLETED | DISCONNECTED;
        // SAFETY: as above.
        unsafe { (table.submit)(acp, REGISTER_MESSAGES, 0, 0, &mask as *const u32 as *const c_void, 0) };
        for id in 1..=5u64 {
            // SAFETY: as above; no notification, so nothing is written outside the object.
            assert_eq!(unsafe { (table.submit)(acp, 20, id, 0, std::ptr::null(), 0) }, S_OK);
        }
        // SAFETY: as above.
        assert_eq!(unsafe { (table.message_count)(acp) }, 2, "the queue held its depth, not all five");
        // Disconnecting posts its own message, and the queue is still full, so that is lost too. Twice is
        // the title's bookkeeping error and is reported as one.
        // SAFETY: as above.
        assert_eq!(unsafe { (table.disconnect)(acp) }, S_OK);
        // SAFETY: as above.
        assert_eq!(unsafe { (table.disconnect)(acp) }, E_FAIL);

        // The two messages the queue kept carry no drop count: they were queued before anything was lost.
        // The count rides on the next message that fits, which is the only way the title learns it fell
        // behind without a channel of its own.
        let mut message = Message::default();
        for expected in [0u32, 0] {
            // SAFETY: as above.
            assert!(unsafe { (table.pop_message)(acp, &mut message) });
            let (kind, dropped) = (message.kind, message.dropped);
            assert_eq!(kind, COMMAND_COMPLETED);
            assert_eq!(dropped, expected);
        }
        // SAFETY: as above; the queue is empty.
        assert_eq!(unsafe { (table.message_count)(acp) }, 0);

        // Now something fits, and it carries the four that were lost: three commands and the disconnect.
        // SAFETY: as above.
        assert_eq!(unsafe { (table.submit)(acp, 20, 99, 0, std::ptr::null(), 0) }, S_OK);
        // SAFETY: as above.
        assert!(unsafe { (table.pop_message)(acp, &mut message) });
        let (kind, dropped) = (message.kind, message.dropped);
        assert_eq!(kind, COMMAND_COMPLETED);
        assert_eq!(dropped, 4, "what the title lost is reported, not silently discarded");
        // SAFETY: as above.
        unsafe { (table.release)(acp) };
    }

    #[test]
    fn a_fresh_object_refuses_to_disconnect_and_a_null_slot_is_not_a_creation() {
        let _turn = reset(64 << 20);
        // SAFETY: a null out slot.
        assert_eq!(unsafe { AcpHalCreate(std::ptr::null_mut()) }, E_INVALIDARG);
        let acp = create();
        // SAFETY: our own object and its table.
        let table = unsafe { *(*acp).vtable };
        // SAFETY: as above.
        assert_eq!(unsafe { (table.disconnect)(acp) }, E_FAIL, "never connected");
        // SAFETY: as above.
        unsafe { (table.release)(acp) };
    }
}
