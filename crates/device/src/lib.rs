//! The device object: the thing the title talks to once it has one, and the reason `d3d12_xs` cannot
//! simply hand over a host `ID3D12Device`.
//!
//! # What this object is
//!
//! A console `ID3D12Device` is a table of **160 slots**. The title reads the pointer out of the object,
//! adds eight times the slot number, and calls what it finds. Slots 0 to 6 are the object methods every
//! D3D12 interface starts with; 7 upward are the device's own, and the console's numbering is not the
//! PC's — the console carries its own methods (`CreateCommandQueueX`, `RegisterPagePool`,
//! `CreateResourceAtAddress`, frame pacing) inside the same table.
//!
//! # The strategy in one sentence
//!
//! Answer what we can honour, and refuse everything else **by name**, so that the first ordinary log
//! says which slots the title actually calls, in what order, with what arguments — instead of us
//! guessing the order from a header file and finding out at the third crash.
//!
//! That matters more than it sounds. Nobody has the console's D3D12 headers. The slot map below was
//! assembled by watching a title call, and every entry in it that is not a PC method is a name someone
//! inferred. So the map is a hypothesis we can improve, and the refusals are how it gets improved: a
//! refusal that names its slot is a measurement.
//!
//! # Two slots worth pointing at
//!
//! **Slot 133, `CreateResourceAtAddress`.** The title asks for a resource *at an address it chose*. On a
//! console that is the GPU's own address space, which the title and the CPU share. On this layer a
//! graphics address is already a CPU address in the pool — which is exactly what `D3D12ConfigureVirtualMemoryX`
//! tells the title — so this slot is where the two halves of the design meet. It is refused today, and it
//! is the first thing in this table that our memory design can serve better than an emulated console
//! address space would.
//!
//! **Slots 78 to 81, frame pacing.** The console tells the driver when a frame is meant to be seen. That
//! is where a steady 30 fps is decided or lost, and it is why the acceptance target says *as rendered,
//! not frame-generated*: whatever we answer here must be the frame's real timing, not a promise.
//!
//! # The rule
//!
//! Nothing here may panic: the caller is Windows, and a panic that cannot unwind through it aborts the
//! title's process. Unmapped slots do not even read their arguments — see [`missing`].

pub mod allocator;
pub mod command_list;
pub mod descriptors;
pub mod fence;
pub mod footprints;
pub mod root;
pub mod heap;
pub mod queue;
pub mod placements;
pub mod resource;

use kaicom::{self as com, Header, HResult, Iid, Table};

/// The console device's slot count. `Table<N>` carries it so a table one method short is a definition
/// error rather than a wild call.
const SLOTS: usize = 160;

/// The device interface identifiers, and the level an identifier names.
///
/// The console goes to `ID3D12Device11`, and its table skips 9 and 10, which is why the ninth entry is
/// level 11 rather than level 9: reading the index as the level would name the object wrong and then
/// apply the older layouts to a title that needs the newer ones.
pub const IID_DEVICE: Iid = com::guid(
    0x1898_19f1,
    0x1db6,
    0x4b57,
    [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
);

pub const DEVICE_LEVELS: [Iid; 9] = [
    com::guid(0x77ac_ce80, 0x638e, 0x4e65, [0x88, 0x95, 0xc1, 0xf2, 0x33, 0x86, 0x86, 0x3e]),
    com::guid(0x30ba_a41e, 0xb15b, 0x475c, [0xa0, 0xbb, 0x1a, 0xf5, 0xc5, 0xb6, 0x43, 0x28]),
    com::guid(0x81da_dc15, 0x2bad, 0x4392, [0x93, 0xc5, 0x10, 0x13, 0x45, 0xc4, 0xaa, 0x98]),
    com::guid(0xe865_df17, 0xa9ee, 0x46f9, [0xa4, 0x63, 0x30, 0x98, 0x31, 0x5a, 0xa2, 0xe5]),
    com::guid(0x8b4f_173b, 0x2fea, 0x4b80, [0x8f, 0x58, 0x43, 0x07, 0x19, 0x1a, 0xb9, 0x5d]),
    com::guid(0xc70b_221b, 0x40e4, 0x4a17, [0x89, 0xaf, 0x02, 0x5a, 0x07, 0x27, 0xa6, 0xdc]),
    com::guid(0x5c01_4b53, 0x68a1, 0x4b9b, [0x8b, 0xd1, 0xdd, 0x60, 0x46, 0xb9, 0x35, 0x8b]),
    com::guid(0x728f_1fa2, 0xea11, 0x4a9f, [0x9b, 0x52, 0x9b, 0x42, 0xa4, 0x84, 0xd5, 0xc9]),
    com::guid(0x5405_c344, 0xd457, 0x444e, [0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a, 0xee, 0x39]),
];

/// Whether the device hands itself out for this identifier: its own, `IUnknown`, or any level.
///
/// The base identifier is listed alongside the levels rather than treated as one of them, because it is
/// not: `ID3D12Device` and `ID3D12Device1` are different tables. Leaving it out — which is what the
/// first draft did, and the test caught it — makes the most common query of all answer `E_NOINTERFACE`,
/// and a title reacts to that by deciding the device is not a device.
fn answers(iid: &Iid) -> bool {
    *iid == IID_DEVICE || *iid == com::IID_UNKNOWN || DEVICE_LEVELS.contains(iid)
}

/// Which device level an identifier names: `0` for the base interface, `1` to `8`, and `11`.
///
/// `None` for both a null identifier and one that is not a device: callers only ever ask "is this a
/// device, and which level", and a title that asked for something else is refused the same way either
/// way.
///
/// # Safety
///
/// `iid` must be null or point at 16 readable bytes.
pub unsafe fn level_of(iid: *const Iid) -> Option<u32> {
    // SAFETY: the caller's contract; each read is 16 bytes.
    unsafe { iid.as_ref() }.and_then(|i| {
        if *i == IID_DEVICE {
            return Some(0);
        }
        DEVICE_LEVELS
            .iter()
            .position(|l| l == i)
            .map(|index| if index == 8 { 11 } else { index as u32 + 1 })
    })
}

/// What a slot is called, as far as anyone knows.
///
/// The names are not from a header. Slots 0 to 6 are PC D3D12's object methods; the rest come from
/// watching a title call this table and matching what each argument list did. `frame pacing`,
/// `register page pool` and `create resource at address` are console-only entries in the same shape.
pub fn slot_name(slot: usize) -> &'static str {
    match slot {
        0 => "QueryInterface",
        1 => "AddRef",
        2 => "Release",
        3 => "GetPrivateData",
        4 => "SetPrivateData",
        // The header's name for slot 5 is `SetPrivateDataInterface`; the earlier draft of this
        // table called it `GetPrivateDataInterface`, and that wrong name is what led to the corruption fixed
        // in the object methods: a reader who trusts it looks for a getter and writes through the third
        // argument, which is an interface passed by value.
        5 => "SetPrivateDataInterface",
        6 => "SetName",
        7 => "GetNodeCount",
        8 => "CreateCommandQueue",
        9 => "CreateCommandAllocator",
        10 => "CreateGraphicsPipelineState",
        11 => "CreateComputePipelineState",
        12 => "CreateCommandList",
        13 => "CheckFeatureSupport",
        14 => "CreateDescriptorHeap",
        15 => "GetDescriptorHandleIncrementSize",
        16 => "CreateRootSignature",
        17 => "CreateConstantBufferView",
        18 => "CreateShaderResourceView",
        19 => "CreateUnorderedAccessView",
        20 => "CreateRenderTargetView",
        21 => "CreateDepthStencilView",
        22 => "CreateSampler",
        23 => "CopyDescriptors",
        24 => "CopyDescriptorsSimple",
        25 => "GetResourceAllocationInfo",
        26 => "GetCustomHeapProperties",
        27 => "CreateCommittedResource",
        28 => "CreateHeap",
        29 => "CreatePlacedResource",
        36 => "CreateFence",
        37 => "GetDeviceRemovedReason",
        38 => "GetCopyableFootprints",
        39 => "CreateQuery",
        41 => "CreatePipelineState",
        48 => "CreateCommandQueueX",
        61 => "CreateSamplerX",
        62 => "CreateComputePipelineStateX",
        69 => "SetDebugFilter",
        70 => "CreatePlacedShaderResourceView",
        71 => "CreatePlacedUnorderedAccessView",
        73 => "CreateCommandListX",
        74 => "RegisterPagePool",
        75 => "UnregisterPagePool",
        76 => "CreateCommittedResourceX",
        78 => "SetFrameInterval",
        79 => "ScheduleFrame",
        80 => "WaitFrame",
        81 => "GetFrameStatistics",
        86 => "CreatePipelineStateFromStream",
        108 => "GetResourceAllocationInfo2",
        127 => "CreateCommittedResource3",
        133 => "CreateResourceAtAddress",
        _ => "unnamed",
    }
}

/// The refusal every unmapped slot returns.
///
/// It takes one argument and reads nothing else. That is deliberate and it is safe on this ABI: the
/// caller passes the rest in registers and cleans up after itself, so a callee that ignores them leaves
/// the machine in exactly the state it expects. Reading them would be the unsafe choice, because an
/// unmapped slot does not know whether the pointer its caller passed is a descriptor or a name.
///
/// Logging which slot was hit is the point of the function. One line per slot per process, because a
/// title that calls an unmapped slot every frame would otherwise bury the log in it, and the count is
/// not what we are after — the identity is.
///
/// # Safety
///
/// `this` must be one of our objects. Nothing else is read.
unsafe extern "system" fn missing<const SLOT: usize>(this: *const Header) -> HResult {
    let _ = this;
    // 160 bits in three words, so the "have we said this one" test is an atomic or rather than a lock
    // on a path the title may take hundreds of times a frame.
    static SEEN: [std::sync::atomic::AtomicU64; 3] = [
        std::sync::atomic::AtomicU64::new(0),
        std::sync::atomic::AtomicU64::new(0),
        std::sync::atomic::AtomicU64::new(0),
    ];
    let word = SLOT / 64;
    let bit = 1u64 << (SLOT % 64);
    // SAFETY: `word` is bounded by 160 slots over three words.
    let first = SEEN[word].fetch_or(bit, std::sync::atomic::Ordering::Relaxed) & bit == 0;
    if first {
        println!(
            "device: slot {slot} ({offset:#05x}) {} refused — not implemented yet",
            slot_name(SLOT),
            slot = SLOT,
            offset = SLOT * 8
        );
    }
    com::DXGI_UNSUPPORTED
}

/// Slot 7. One card, one node.
pub extern "system" fn node_count(_this: *const Header) -> u32 {
    1
}

/// Slot 6. The title's own debug name for an object, which is the cheapest useful information there is:
/// it says what a resource *is*, in the title's words, at the moment it is created.
///
/// # Safety
///
/// `name` must be null or a NUL-terminated UTF-16 string.
pub unsafe extern "system" fn set_name(_this: *const Header, name: *const u16) -> HResult {
    if name.is_null() {
        return com::S_OK;
    }
    // SAFETY: the contract says the string is terminated; the scan stops at the terminator and is
    // bounded so a title that forgets to terminate cannot walk the whole address space.
    let text = unsafe {
        let mut len = 0usize;
        while len < 4096 && *name.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(name, len))
    };
    println!("device: named {text:?}");
    com::S_OK
}

/// Slot 13. Refused, with the feature id and buffer size logged.
///
/// A wrong "yes" here is worse than a refusal: the title would then use a feature it believes was
/// granted, and the failure would surface as wrong pixels or a fault far from this call. The log line
/// is how the console's feature enum gets learned — which ids appear, and how big each answer is.
///
/// # Safety
///
/// `params` must be null or point at `size` writable bytes.
pub unsafe extern "system" fn check_feature_support(
    _this: *const Header,
    feature: u32,
    params: *mut core::ffi::c_void,
    size: u32,
) -> HResult {
    let _ = params;
    note_feature_query(feature, size);
    com::DXGI_UNSUPPORTED
}

/// Refusals are recorded once per distinct feature, and told to be told once.
///
/// A title may ask this per texture — a format-support probe on every `CreateResource` is a normal
/// thing for an engine to do — and the answer never changes, so an unconditional print here is I/O in a
/// hot path that buries the very log this refusal exists to produce. Whether a query was already seen
/// is returned rather than hidden, so the deduplication is something a test can hold on to.
fn note_feature_query(feature: u32, size: u32) -> bool {
    static ASKED: std::sync::OnceLock<std::sync::Mutex<Vec<u32>>> = std::sync::OnceLock::new();
    let asked = ASKED.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    let mut seen = asked.lock().unwrap_or_else(|p| p.into_inner());
    if seen.contains(&feature) {
        return false;
    }
    seen.push(feature);
    println!(
        "device: CheckFeatureSupport({feature:#x}) for {size} bytes refused — answering yes without \
         knowing the struct would be worse"
    );
    true
}

/// Slot 15. One descriptor handle, how wide it is, by heap type.
///
/// These are the console's numbers and not PC D3D12's, which is the whole reason this is written down
/// rather than copied from a header: on PC the four heaps are 32, 64, 32, 32, and here the second is
/// *smaller* than PC's and the last two four times larger. A title that sized a heap with PC's
/// increments would write past the end of one we laid out with ours, and the corruption would show up
/// as a resource that reads back wrong rather than as a call that failed.
///
/// The values come from an implementation that runs this title. Which heap each index is has not been
/// confirmed — only that the array is what that implementation answers with, and that answering 0 for a
/// kind outside it is what keeps an unknown heap from being sized at all.
pub extern "system" fn descriptor_increment(_this: *const Header, kind: u32) -> u32 {
    [32, 16, 128, 128]
        .get(kind as usize)
        .copied()
        .unwrap_or(0)
}

/// Slot 37. Nothing has gone wrong with the card, which is true right now and will not be for long.
///
/// This is not a stub to be proud of: when the card *is* lost, the title's recovery path runs through
/// here, and answering success past that point hides the reason and keeps the title drawing into a
/// device that no longer exists. It belongs rewritten the day there is a card-loss path to report.
/// What `GetResourceAllocationInfo` hands back: how many bytes, and what they must begin on.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllocationInfo {
    pub size: u64,
    pub alignment: u64,
}

/// `D3D12_RESOURCE_ALLOCATION_INFO1`: where one resource goes inside a heap, as slot 108 reports it.
///
/// The order is the header's — `Offset`, `Alignment`, `SizeInBytes` — which is not the order size-first would
/// suggest, so it is pinned the same way the descriptions are: a swapped pair here puts every resource at the
/// wrong address inside the title's own heap.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllocationInfo1 {
    pub offset: u64,
    pub alignment: u64,
    pub size: u64,
}

const _: () = assert!(std::mem::size_of::<AllocationInfo1>() == 24);
const _: () = assert!(std::mem::offset_of!(AllocationInfo1, alignment) == 8);
const _: () = assert!(std::mem::offset_of!(AllocationInfo1, size) == 16);

/// The console's default resource alignment: the number in [`xg::DEFAULT_RESOURCE_ALIGNMENT`], which the pool
/// is obliged to place on too. Named locally so the arithmetic below reads naturally; **defined once in
/// `xg`** so slot 25's answer and the pool's granule cannot drift apart — see that constant for what happens
/// if they do.
const DEFAULT_ALIGNMENT: u64 = xg::DEFAULT_RESOURCE_ALIGNMENT;

/// Slot 25. How big is this resource, and what must it start on.
///
/// This is the first slot in the table that answers about memory rather than about the device, and it is
/// the reason the last two rounds went where they did: the size is `xg::linear_allocation` — the
/// `LINEAR` footprint rule the driver itself reported in `spike/linear-footprint.c`, applied through
/// `xg::format_info`, which works because the description's `format` field is a `DXGI_FORMAT`.
///
/// The convention comes from the implementation that runs this title today: the struct is returned through
/// a hidden pointer that arrives **first**, ahead of `this`, and that same pointer is the return value. A
/// resource we cannot size is not an error code — it is `{ size: u64::MAX, alignment: 0 }`, which is what
/// D3D12 specifies for an invalid description and what the reference writes; a title that ignores the
/// answer gets a size it can recognise rather than an `HRESULT` it may not check.
///
/// **The alignment answered here constrains the pool, and the constraint runs the direction that breaks at
/// first launch.** We say 64 KiB, so the title is entitled to place the next resource 64 KiB after the
/// last. If the pool's registry were built demanding its 2 MiB page granularity of *placements*, the
/// title's own placements would be refused at creation — a refusal in our code, for a request that was
/// correct by the number we handed out. The registry takes its granularity as an argument precisely so
/// this line can set it, and the 2 MiB figure stays where it belongs: the granularity of the *watch*,
/// which is a cost decision, not an ownership one.
///
/// # Safety
///
/// `out` must point at room for the struct — it is the caller's return slot, so a caller that invoked the
/// method asked for it. `descs` must be null, or valid for `count` descriptions.
pub unsafe extern "system" fn allocation_info(
    out: *mut AllocationInfo,
    _this: *const Header,
    _visible: u32,
    count: u32,
    descs: *const xg::ResourceDesc,
) -> *mut AllocationInfo {
    // SAFETY: the title passes `count` descriptions, which is the same contract the reference relies on.
    let list = if descs.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(descs, count as usize) }
    };
    let info = place_batch(list, |_, _| {});
    // SAFETY: the caller passed room for the struct, since it is the caller's return slot.
    unsafe { out.write(info) };
    out
}

/// Place a batch of resources one after another, each on the alignment we answer with, telling `each` where
/// every one lands.
///
/// A batch is not a sum of sizes: each resource starts on the default alignment, so a 12 800-byte texture
/// followed by another costs 64 KiB plus 12 800, not 25 600. Getting that wrong makes the second resource
/// overlap the first in the title's own arithmetic, which is a corrupted texture with no error anywhere.
///
/// Slots 25 and 108 both run this function, so the two answers cannot disagree about how big a heap is: slot 108
/// only reports the intermediate positions, which is what a caller making one heap for several resources needs
/// in order to write into the right place.
///
/// A description with no computable footprint ends the batch with the documented impossible answer — `u64::MAX`
/// and no alignment — and no further placements are reported, because the batch has been declared impossible and
/// a position inside it would be a number with no meaning.
fn place_batch(
    descs: &[xg::ResourceDesc],
    mut each: impl FnMut(usize, AllocationInfo1),
) -> AllocationInfo {
    let mut total = AllocationInfo { size: 0, alignment: DEFAULT_ALIGNMENT };
    for (i, desc) in descs.iter().enumerate() {
        let Some(size) = xg::linear_allocation(desc) else {
            return AllocationInfo { size: u64::MAX, alignment: 0 };
        };
        let at = total.size.next_multiple_of(DEFAULT_ALIGNMENT);
        each(i, AllocationInfo1 { offset: at, alignment: DEFAULT_ALIGNMENT, size: size as u64 });
        total.size = at.saturating_add(size.min(u64::MAX as usize) as u64);
    }
    total
}

/// Slot 108, `GetResourceAllocationInfo2`: slot 25's sizing for the newer description, and it also writes where
/// each resource goes inside the heap.
///
/// The description is `D3D12_RESOURCE_DESC1`, which is the plain one with a sampler-feedback mip region appended
/// ([`xg::ResourceDesc1`]); the region changes no footprint, so this slot shares the arithmetic rather than
/// restating it. `_visible` is the visible node mask, which one GPU and one adapter index make a formality.
///
/// # Safety
///
/// `out` must be room for one [`AllocationInfo`], since it is the caller's return slot; `descs` must be room for
/// `count` descriptions or null; `each` must be room for `count` placements or null.
pub unsafe extern "system" fn allocation_info2(
    out: *mut AllocationInfo,
    _this: *const Header,
    _visible: u32,
    count: u32,
    descs: *const xg::ResourceDesc1,
    each: *mut AllocationInfo1,
) -> *mut AllocationInfo {
    // SAFETY: the title passes `count` descriptions, the contract slot 25 already relies on.
    let list: &[xg::ResourceDesc1] = if descs.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(descs, count as usize) }
    };
    let plain: Vec<xg::ResourceDesc> = list.iter().map(xg::ResourceDesc1::plain).collect();
    let info = place_batch(&plain, |i, one| {
        if !each.is_null() {
            // SAFETY: the title passes room for `count` entries, and `i` is below `count` because it indexes
            // the same slice.
            unsafe { each.add(i).write(one) };
        }
    });
    // SAFETY: the caller's own return slot.
    unsafe { out.write(info) };
    out
}

pub extern "system" fn device_removed_reason(_this: *const Header) -> HResult {
    com::S_OK
}

/// Slot 69. The debug error filter, accepted and forgotten.
///
/// Nothing reads the argument, so nothing is read: the caller passes it in a register and cleans up
/// itself, which is what makes ignoring it safe rather than lucky.
pub extern "system" fn debug_filter(_this: *const Header) -> HResult {
    com::S_OK
}

/// A range of title memory handed to the device as a page pool, device method 0x250.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PagePool {
    /// The device address the range starts at — in this design, a CPU address too.
    pub address: u64,
    /// The length in pages, as the title counted them.
    pub pages: u32,
}

/// A page is 64 KiB here, which is an inference and says so: the only hard evidence is that the
/// implementation running this title requires the address to be 64 KiB aligned, and a page size that
/// is not the alignment a call insists on would be a strange choice. If the first launch shows pools
/// whose implied sizes are nonsense, this is the number to change.
pub const PAGE: u64 = 65_536;

impl PagePool {
    /// The range's length in bytes under that reading of `pages`.
    pub fn bytes(self) -> usize {
        self.pages as usize * PAGE as usize
    }
}

/// Every pool the title has registered, by handle.
static POOLS: std::sync::Mutex<Vec<Option<PagePool>>> = std::sync::Mutex::new(Vec::new());

fn pools() -> std::sync::MutexGuard<'static, Vec<Option<PagePool>>> {
    POOLS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What is registered, for the rest of the layer and for tests.
pub fn page_pools() -> Vec<PagePool> {
    pools().iter().flatten().copied().collect()
}

/// Slot 74. The title tells the device that a range of its memory is available for streaming, and gets
/// a handle back.
///
/// The reference implementation notes this and does nothing with it, and this does not either — not
/// from disagreement, but because what the range is *for* is only visible once something streams
/// through it. What it is worth now is the log line: it is the title saying out loud how much memory it
/// intends to move, in its own words, before any of our code decides anything.
///
/// # Safety
///
/// `out` must point at a writable `usize`.
pub unsafe extern "system" fn register_page_pool(
    _this: *const Header,
    address: u64,
    pages: u32,
    out: *mut usize,
) -> HResult {
    if out.is_null() || pages == 0 || !address.is_multiple_of(PAGE) {
        return com::E_INVALIDARG;
    }
    let pool = PagePool { address, pages };
    let mut registered = pools();
    // Freed handles are reused. A title that registers a pool per level and releases it again would
    // otherwise grow this list forever, and a handle list that outlives the game's memory is the same
    // mistake as a leak with better documentation.
    let handle = match registered.iter().position(|slot| slot.is_none()) {
        Some(free) => {
            registered[free] = Some(pool);
            free + 1
        }
        None => {
            registered.push(Some(pool));
            registered.len()
        }
    };
    println!(
        "device: page pool {handle} registered at {address:#x}: {} pages, {} MiB",
        pool.pages,
        pool.bytes() >> 20
    );
    // SAFETY: checked non-null above, and the title passes room for a handle.
    unsafe { out.write(handle) };
    com::S_OK
}

/// Slot 75. Give a page pool back. An unknown or already-released handle is refused rather than
/// ignored, because the difference between those two is a title's bug we would rather see.
pub extern "system" fn unregister_page_pool(_this: *const Header, handle: usize) -> HResult {
    // Zero is not a handle this function ever handed out, and `handle - 1` below is what makes that
    // worth checking rather than leaving to the bounds check.
    if handle == 0 {
        return com::E_INVALIDARG;
    }
    let mut registered = pools();
    match registered.get_mut(handle - 1) {
        Some(Some(pool)) => {
            println!(
                "device: page pool {handle} released: {:#x}, {} MiB",
                pool.address,
                pool.bytes() >> 20
            );
            registered[handle - 1] = None;
            com::S_OK
        }
        _ => com::E_INVALIDARG,
    }
}

/// Slot 0. The device answers for `IUnknown` and for every device level; anything else is refused with
/// a null out pointer.
///
/// # Safety
///
/// `this` must be one of our objects; `iid` and `out` follow COM's contract.
pub unsafe extern "system" fn query_interface(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract; a null identifier answers nothing.
    let known = unsafe { iid.as_ref() }.is_some_and(answers);
    unsafe { com::answer(iid, if known { Some(this) } else { None }, out) }
}

/// The device's table. Every slot is filled: mapped ones with an answer, the rest with [`missing`] so a
/// call reports the slot it landed on.
///
/// Each unmapped slot gets its **own** instantiation of the refusal, which is why the list below is
/// spelled out: the slot number is a const generic, and one shared function could not say which of the
/// 160 it was. A null slot would be worse than any of this — it is a call to address zero, the one
/// failure that cannot be logged.
///
/// The order of this file is the table's order, so a slot's answer can be read off the source without
/// counting.
macro_rules! refusals {
    ($which:expr, $($slot:literal),+ $(,)?) => {
        match $which {
            $($slot => missing::<$slot> as *const (),)+
            // Unreachable with the full list below, and required by the compiler without it.
            _ => std::ptr::null(),
        }
    };
}

static FUNCTIONS: Table<{ SLOTS }> = {
    let mut f = [std::ptr::null(); SLOTS];
    let mut i = 0;
    while i < SLOTS {
        f[i] = refusals!(i, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100,101,102,103,104,105,106,107,108,109,110,111,112,113,114,115,116,117,118,119,120,121,122,123,124,125,126,127,128,129,130,131,132,133,134,135,136,137,138,139,140,141,142,143,144,145,146,147,148,149,150,151,152,153,154,155,156,157,158,159);
        i += 1;
    }
    // The answers that exist, placed after the fill so each one reads as a decision rather than as a
    // line in a wall.
    f[0] = query_interface as *const ();
    f[1] = com::add_ref as *const ();
    f[2] = com::release as *const ();
    f[3] = get_private_data as *const ();
    f[4] = set_private_data as *const ();
    f[5] = set_private_data_interface as *const ();
    f[6] = set_name as *const ();
    f[7] = node_count as *const ();
    f[12] = command_list::create_command_list as *const ();
    f[13] = check_feature_support as *const ();
    f[38] = footprints::copyable_footprints as *const ();
    f[16] = root::create_root_signature as *const ();
    f[17] = descriptors::create_constant_buffer_view as *const ();
    f[18] = descriptors::create_shader_resource_view as *const ();
    f[19] = descriptors::create_unordered_access_view as *const ();
    f[20] = descriptors::create_render_target_view as *const ();
    f[21] = descriptors::create_depth_stencil_view as *const ();
    f[22] = descriptors::create_sampler as *const ();
    f[23] = descriptors::copy_descriptors as *const ();
    f[24] = descriptors::copy_descriptors_simple as *const ();
    f[15] = descriptor_increment as *const ();
    f[25] = allocation_info as *const ();
    f[108] = allocation_info2 as *const ();
    f[133] = resource::create_placed_resource_at_address as *const ();
    f[8] = queue::create_command_queue as *const ();
    f[9] = allocator::create_command_allocator as *const ();
    f[14] = heap::create_descriptor_heap as *const ();
    f[36] = fence::create_fence as *const ();
    f[37] = device_removed_reason as *const ();
    f[69] = debug_filter as *const ();
    f[74] = register_page_pool as *const ();
    f[75] = unregister_page_pool as *const ();
    Table(f)
};

/// Slot 3. Private data is the title's own scratch space on an object, keyed by a GUID it invented.
///
/// Nothing is retained, which is stated rather than hidden: the honest answer to a lookup is
/// `DXGI_ERROR_NOT_FOUND`, and it is accurate — there is none here. Retaining it would be a map keyed
/// by GUID on a path the title may take during creation, and no behaviour in this title is known to
/// depend on reading its own data back. If one does, this is the line that changes.
///
/// # Safety
///
/// `value` must be null or point at the size it says it points at.
pub unsafe extern "system" fn get_private_data(
    _this: *const Header,
    guid: *const Iid,
    size: *mut u32,
    value: *mut core::ffi::c_void,
) -> HResult {
    let _ = (guid, value);
    if size.is_null() {
        return com::E_INVALIDARG;
    }
    // SAFETY: checked non-null above; the caller's contract is that it is one dword it reads.
    unsafe { *size = 0 };
    com::DXGI_NOT_FOUND
}

/// Slot 4. Accepted and dropped, see [`get_private_data`] for why that is the honest pair.
///
/// # Safety
///
/// `data` must be null or point at `size` readable bytes; nothing here reads them.
pub unsafe extern "system" fn set_private_data(
    _this: *const Header,
    guid: *const Iid,
    size: u32,
    data: *const core::ffi::c_void,
) -> HResult {
    let _ = (guid, size, data);
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        println!("device: private data accepted and not retained; a later lookup says NOT_FOUND");
    }
    com::S_OK
}

/// Slot 5: `SetPrivateDataInterface`, which **tags** an object with an interface pointer.
///
/// There is no `GetPrivateDataInterface` anywhere in `d3d12.h` — that name is D3D11 and DXGI — and the
/// difference is not a naming quarrel. Here the third argument is the interface pointer **by value**, the
/// thing being tagged, not an out-pointer to receive one. This function used to be written against the
/// DXGI shape and wrote a null through it, which put a null into the first word of whatever object the
/// title was tagging: its vtable pointer. Every object in this layer shares this slot, so the damage was
/// not confined to the object the title was holding.
///
/// We keep no private-data store, so the tag is accepted and dropped, exactly as slot 4 says of bytes: a
/// later `GetPrivateData` answers `NOT_FOUND`, which the API permits.
///
/// # Safety
///
/// `name` must be null or 16 readable bytes. `object` is the caller's interface pointer: this function
/// neither reads through it nor keeps it, so a live `IUnknown` or null is all it has to be.
pub unsafe extern "system" fn set_private_data_interface(
    _this: *const Header,
    name: *const Iid,
    object: *const core::ffi::c_void,
) -> HResult {
    let _ = (name, object);
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        println!("device: an interface tag accepted and not retained; a later lookup says NOT_FOUND");
    }
    com::S_OK
}

/// The device itself. One per process, permanent: releasing it must not free a `static`, and a title
/// that tears the device down at shutdown and queries it afterwards still gets a live object.
pub static DEVICE: Header = Header::permanent(&FUNCTIONS);

/// Hand the device to a caller as one of its interfaces.
///
/// # Safety
///
/// `iid` and `out` follow COM's contract: an identifier to read and room for one pointer.
pub unsafe fn create(iid: *const Iid, out: *mut *const Header) -> HResult {
    // A creation call hands out a reference when it succeeds; the device is permanent, so the failure
    // path has nothing to drop.
    // SAFETY: the caller's contract; a null identifier answers nothing.
    let known = unsafe { iid.as_ref() }.is_some_and(answers);
    unsafe { com::answer(iid, if known { Some(&DEVICE) } else { None }, out) }
}

#[cfg(test)]
mod tests {
    /// A 2D texture description, the way the title would fill one: dimension 3, one mip, RGBA8.
    fn texture(format: u32, width: u64, height: u32) -> xg::ResourceDesc {
        xg::ResourceDesc { dimension: 3, format, width, height, mips: 1, ..Default::default() }
    }

    #[test]
    fn slot_25_answers_the_measured_linear_size_and_the_default_alignment() {
        // 262144 is what `spike/linear-footprint.c` reported for a linear rgba8 256x256; the alignment is
        // the console's default, not the 32-byte pitch alignment, because this answer governs where the
        // title puts the *next* resource.
        let mut out = AllocationInfo { size: 0, alignment: 0 };
        let d = texture(28, 256, 256);
        let back = unsafe { allocation_info(&mut out, std::ptr::null(), 0, 1, &d) };
        assert!(std::ptr::eq(back, &out), "the return value is the caller's own slot");
        assert_eq!(out, AllocationInfo { size: 262144, alignment: 65536 });
    }

    #[test]
    fn a_batch_is_placed_on_the_alignment_rather_than_packed_tight() {
        // r8 at 100x100: rows pad to 128, so 12 800 bytes each. The second one does not start at 12 800 —
        // it starts at 64 KiB, because that is the alignment we answered with. A tight sum here would put
        // the two resources on top of each other in the title's arithmetic.
        let mut out = AllocationInfo { size: 0, alignment: 0 };
        let both = [texture(61, 100, 100), texture(61, 100, 100)];
        unsafe { allocation_info(&mut out, std::ptr::null(), 0, 2, both.as_ptr()) };
        assert_eq!(out.size, 65536 + 12800);
        assert_eq!(out.alignment, 65536);
    }

    #[test]
    fn a_resource_we_cannot_size_is_the_failure_shape_rather_than_an_error_code() {
        // DXGI_FORMAT 0 (UNKNOWN) has no size. The answer is SIZE_MAX with alignment 0, which is what the
        // API specifies and what the running reference writes: the title can test the number, and may not
        // test an HRESULT at all.
        let mut out = AllocationInfo { size: 7, alignment: 7 };
        let d = texture(0, 256, 256);
        unsafe { allocation_info(&mut out, std::ptr::null(), 0, 1, &d) };
        assert_eq!(out, AllocationInfo { size: u64::MAX, alignment: 0 });
    }

    #[test]
    fn an_empty_batch_answers_zero_rather_than_reading_past_the_pointer() {
        let mut out = AllocationInfo { size: 7, alignment: 7 };
        let back = unsafe { allocation_info(&mut out, std::ptr::null(), 0, 0, std::ptr::null()) };
        assert_eq!(out, AllocationInfo { size: 0, alignment: 65536 });
        assert!(std::ptr::eq(back, &out));
    }

    #[test]
    fn slot_25_is_answered_and_no_longer_a_refusal() {
        assert_eq!(FUNCTIONS.slot(25), allocation_info as *const ());
        assert_eq!(slot_name(25), "GetResourceAllocationInfo");
    }

    use super::*;

    #[test]
    fn every_slot_is_filled_so_no_call_lands_on_address_zero() {
        for slot in 0..SLOTS {
            assert!(!FUNCTIONS.slot(slot).is_null(), "slot {slot} is null");
        }
        assert!(FUNCTIONS.slot(SLOTS).is_null(), "and there is no slot beyond the end");
    }

    #[test]
    fn the_object_methods_are_where_com_puts_them() {
        assert_eq!(FUNCTIONS.slot(0), query_interface as *const ());
        assert_eq!(FUNCTIONS.slot(1), com::add_ref as *const ());
        assert_eq!(FUNCTIONS.slot(2), com::release as *const ());
    }

    #[test]
    fn one_card_means_one_node() {
        assert_eq!(node_count(std::ptr::null()), 1);
    }

    #[test]
    fn the_device_answers_for_every_level_it_claims() {
        let mut out: *const Header = std::ptr::without_provenance_mut(0x1);
        for iid in DEVICE_LEVELS.iter().chain([IID_DEVICE].iter()) {
            // SAFETY: identifiers on the stack and our own slot.
            let hr = unsafe { create(iid, &mut out) };
            assert_eq!(hr, com::S_OK, "{}", com::guid_text(iid));
            assert_eq!(out, &DEVICE, "the device is its own identity at every level");
        }
        let other = com::guid(0xdead_beef, 0, 0, [0; 8]);
        let mut out2: *const Header = std::ptr::without_provenance_mut(0x2);
        // SAFETY: as above.
        assert_eq!(unsafe { create(&other, &mut out2) }, com::E_NOINTERFACE);
        assert!(out2.is_null());
    }

    #[test]
    fn the_level_number_is_not_the_table_index() {
        // SAFETY: identifiers on the stack.
        assert_eq!(unsafe { level_of(&IID_DEVICE) }, Some(0));
        // SAFETY: as above.
        assert_eq!(unsafe { level_of(&DEVICE_LEVELS[8]) }, Some(11));
        // SAFETY: as above.
        assert_eq!(unsafe { level_of(&DEVICE_LEVELS[0]) }, Some(1));
        // SAFETY: as above.
        assert_eq!(unsafe { level_of(&com::guid(1, 2, 3, [4; 8])) }, None);
        // SAFETY: null is the case under test.
        assert_eq!(unsafe { level_of(std::ptr::null()) }, None);
    }

    #[test]
    fn the_interesting_slots_have_names_because_somebody_had_to_watch() {
        // These three are why the map is worth keeping as data: two of them are the memory design and
        // the frame-rate target, and neither exists on the PC.
        assert_eq!(slot_name(133), "CreateResourceAtAddress");
        assert_eq!(slot_name(80), "WaitFrame");
        assert_eq!(slot_name(74), "RegisterPagePool");
        assert_eq!(slot_name(13), "CheckFeatureSupport");
        assert_eq!(slot_name(159), "unnamed");
    }

    #[test]
    fn a_name_reaches_the_log_and_a_null_name_is_harmless() {
        // The title's debug names are the cheapest information about what a resource is for.
        let name: Vec<u16> = "BackBuffer".encode_utf16().chain([0]).collect();
        // SAFETY: our own terminated string; the object pointer is never read.
        assert_eq!(unsafe { set_name(std::ptr::null(), name.as_ptr()) }, com::S_OK);
        // SAFETY: null is the case under test.
        assert_eq!(unsafe { set_name(std::ptr::null(), std::ptr::null()) }, com::S_OK);
    }

    #[test]
    fn an_unmapped_slot_refuses_without_reading_its_arguments() {
        // The last slot in the table, which nothing serves and nothing plans to. It used to be slot 133, and
        // that choice is a lesson worth keeping: this test handed one null argument to whatever the slot held,
        // which was harmless while the slot was a stub reading nothing and became a segfault the day slot 133
        // became `CreatePlacedResourceX1`, because the real signature takes six arguments and the five beyond
        // the first arrive as whatever the registers held. A test that calls a slot blind is only as safe as the
        // slot's silence; pin the example to a slot that will stay silent, and give a real slot real tests.
        let last = SLOTS - 1;
        // SAFETY: the refusal reads nothing but the object pointer, which here is null on purpose.
        let hr = unsafe {
            std::mem::transmute::<*const (), unsafe extern "system" fn(*const Header) -> HResult>(
                FUNCTIONS.slot(last),
            )(std::ptr::null())
        };
        assert_eq!(hr, com::DXGI_UNSUPPORTED);
    }

    /// The pools are one global list, so the tests that touch them take turns the same way the
    /// allocator's tests do — without it, two threads assert about handles the other one made.
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn pools_turn() -> std::sync::MutexGuard<'static, ()> {
        TURN.lock().unwrap_or_else(|p| p.into_inner())
    }

    #[test]
    fn descriptor_handles_are_the_console_sizes_not_pcs() {
        let increment = |kind| descriptor_increment(std::ptr::null(), kind);
        assert_eq!(
            (0..4).map(increment).collect::<Vec<_>>(),
            vec![32, 16, 128, 128],
            "PC would say 32, 64, 32, 32"
        );
        assert_eq!(increment(4), 0, "an unknown heap is sized at nothing");
    }

    #[test]
    fn a_page_pool_is_registered_and_given_back() {
        let _turn = pools_turn();
        let mut handle = 0usize;
        let pool = 0x1_0000_0000u64;
        // 2048 pages of 64 KiB is 128 MiB.
        assert_eq!(
            unsafe { register_page_pool(std::ptr::null(), pool, 2048, &mut handle) },
            com::S_OK
        );
        assert_eq!(page_pools(), vec![PagePool { address: pool, pages: 2048 }]);
        assert_eq!(page_pools()[0].bytes(), 128 << 20);
        assert_eq!(unregister_page_pool(std::ptr::null(), handle), com::S_OK);
        assert!(page_pools().is_empty(), "released means gone from the list");
        // The same handle comes back rather than a new one each time.
        assert_eq!(
            unsafe { register_page_pool(std::ptr::null(), pool, 1, &mut handle) },
            com::S_OK
        );
        assert_eq!(handle, page_pools().len(), "a freed handle is reused");
        assert_eq!(unregister_page_pool(std::ptr::null(), handle), com::S_OK);
    }

    #[test]
    fn a_refused_feature_query_is_said_once_and_a_repeat_is_silent() {
        // The answer is constant, so repeating it is only I/O: a title that probes per texture would
        // drown the log that the refusal was written to produce.
        assert!(note_feature_query(0x4A, 16), "the first time a feature is asked is news");
        assert!(!note_feature_query(0x4A, 16), "the second time is not");
        assert!(note_feature_query(0x4B, 16), "a different feature is its own news");
    }

    #[test]
    fn a_page_pool_that_cannot_be_a_pool_is_refused() {
        let _turn = pools_turn();
        let mut handle = 0usize;
        let ok = 0x1_0000_0000u64;
        // A null out pointer is refused before anything is recorded.
        assert_eq!(
            unsafe { register_page_pool(std::ptr::null(), ok, 8, std::ptr::null_mut()) },
            com::E_INVALIDARG
        );
        assert!(page_pools().is_empty());
        // An empty pool says nothing, and a misaligned address cannot be one.
        assert_eq!(
            unsafe { register_page_pool(std::ptr::null(), ok, 0, &mut handle) },
            com::E_INVALIDARG
        );
        assert_eq!(
            unsafe { register_page_pool(std::ptr::null(), ok + 1, 8, &mut handle) },
            com::E_INVALIDARG
        );
        assert!(page_pools().is_empty(), "a refusal records nothing");
        // And handles that were never handed out, or already returned, are refused rather than
        // quietly accepted: the difference between those two is a bug in the title.
        assert_eq!(unregister_page_pool(std::ptr::null(), 0), com::E_INVALIDARG);
        assert_eq!(unregister_page_pool(std::ptr::null(), 999_999), com::E_INVALIDARG);
    }

    /// The newer description, built field by field from a plain one.
    fn desc1(d: &xg::ResourceDesc) -> xg::ResourceDesc1 {
        xg::ResourceDesc1 {
            dimension: d.dimension,
            alignment: d.alignment,
            width: d.width,
            height: d.height,
            depth_or_array: d.depth_or_array,
            mips: d.mips,
            format: d.format,
            samples: d.samples,
            quality: d.quality,
            layout: d.layout,
            flags: d.flags,
            mip_region: [0; 3],
        }
    }

    #[test]
    fn slot_108_and_slot_25_never_disagree_about_the_size_of_a_heap() {
        let descs = [texture(28, 256, 256), texture(61, 100, 100)];
        let ones: Vec<xg::ResourceDesc1> = descs.iter().map(desc1).collect();
        let mut plain = AllocationInfo { size: 0, alignment: 0 };
        let mut newer = AllocationInfo { size: 0, alignment: 0 };
        let mut each = [AllocationInfo1::default(); 2];
        // SAFETY: our own arrays, sized as the counts say.
        unsafe {
            allocation_info(&mut plain, std::ptr::null(), 0, 2, descs.as_ptr());
        }
        let back = unsafe {
            allocation_info2(&mut newer, std::ptr::null(), 0, 2, ones.as_ptr(), each.as_mut_ptr())
        };
        assert!(std::ptr::eq(back, &newer), "the return value is the caller's own slot");
        assert_eq!(newer, plain, "two slots sizing one batch must answer one number");
        assert_eq!(each[0], AllocationInfo1 { offset: 0, alignment: 65536, size: 262144 });
        assert_eq!(
            each[1],
            AllocationInfo1 { offset: 262144, alignment: 65536, size: 12800 },
            "the second resource starts on the alignment, not hard against the first"
        );
        assert_eq!(newer.size, each[1].offset + each[1].size, "the heap ends where its last resource does");
    }

    #[test]
    fn a_placement_array_the_title_did_not_offer_is_not_written_to() {
        let descs = [desc1(&texture(61, 100, 100))];
        let mut out = AllocationInfo { size: 0, alignment: 0 };
        // SAFETY: one description, and a null placement array, which is the caller asking for the total only.
        unsafe {
            allocation_info2(&mut out, std::ptr::null(), 0, 1, descs.as_ptr(), std::ptr::null_mut());
        }
        assert_eq!(out, AllocationInfo { size: 12800, alignment: 65536 });
    }

    #[test]
    fn the_impossible_answer_leaves_the_placements_alone() {
        // Format 0 has no size, so the batch is impossible and the answer is the documented `u64::MAX`. A
        // position inside a heap that cannot exist would be a number with no meaning, so none is written —
        // the sentinels here are what prove it.
        let descs = [desc1(&texture(61, 100, 100)), desc1(&texture(0, 256, 256))];
        let sentinel = AllocationInfo1 { offset: u64::MAX, alignment: u64::MAX, size: u64::MAX };
        let mut each = [sentinel; 2];
        let mut out = AllocationInfo { size: 7, alignment: 7 };
        // SAFETY: our own arrays.
        unsafe {
            allocation_info2(&mut out, std::ptr::null(), 0, 2, descs.as_ptr(), each.as_mut_ptr());
        }
        assert_eq!(out, AllocationInfo { size: u64::MAX, alignment: 0 });
        assert_eq!(each[0], AllocationInfo1 { offset: 0, alignment: 65536, size: 12800 });
        assert_eq!(each[1], sentinel, "the failing resource is given no position");
    }

    #[test]
    fn the_newer_description_is_read_where_the_title_writes_it() {
        // The layout proof, done in raw bytes at the header's offsets: if a field sat at the wrong address the
        // footprint would not be the one the plain description gives for the same texture.
        //
        // The buffer is 8-aligned on purpose. The description holds `u64` fields, so the title's own struct is
        // 8-aligned and reading a slice of it requires no more than that; a plain `[u8; 64]` on the stack is
        // 1-aligned, which is undefined to hand to `slice::from_raw_parts` — the debug build's precondition
        // check aborted the first version of this test, and it was right to.
        #[repr(align(8))]
        struct Raw([u8; 64]);
        let mut raw = Raw([0u8; 64]);
        raw.0[0x00..0x04].copy_from_slice(&3u32.to_ne_bytes()); // dimension: texture 2D
        raw.0[0x10..0x18].copy_from_slice(&256u64.to_ne_bytes()); // width
        raw.0[0x18..0x1c].copy_from_slice(&256u32.to_ne_bytes()); // height
        raw.0[0x1e..0x20].copy_from_slice(&1u16.to_ne_bytes()); // mip levels
        raw.0[0x20..0x24].copy_from_slice(&28u32.to_ne_bytes()); // format: RGBA8
        let mut out = AllocationInfo { size: 0, alignment: 0 };
        let mut one = AllocationInfo1::default();
        // SAFETY: 64 readable bytes, which is the size of the description, and one placement slot.
        unsafe {
            allocation_info2(&mut out, std::ptr::null(), 0, 1, raw.0.as_ptr().cast(), &mut one);
        }
        assert_eq!(out.size, 262144, "the same answer the plain description gives");
        assert_eq!(one.size, 262144);
        // The sampler-feedback region lives at 0x34 and changes no footprint: fill it and ask again.
        raw.0[0x34..0x40].copy_from_slice(&[7u8; 12]);
        // SAFETY: as above.
        unsafe {
            allocation_info2(&mut out, std::ptr::null(), 0, 1, raw.0.as_ptr().cast(), &mut one);
        }
        assert_eq!(out.size, 262144, "a filled mip region still sizes the same texture");
    }
}
