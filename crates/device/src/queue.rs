//! `ID3D12CommandQueue` — device slot 8, and the object a frame dies on if it is wrong.
//!
//! # What this object honestly is today
//!
//! Nothing here reaches the card. There is no submission path yet: no command-list parsing, no Vulkan
//! command buffer, no queue family. What this file provides instead is a queue that **accepts work and
//! completes it immediately**, which is a decision rather than a placeholder, and the reasoning is worth
//! having written down before it is replaced.
//!
//! A D3D12 title's control flow is a conversation with a fence: record, submit, `Signal(fence, n)`, and then
//! either spin on `GetCompletedValue` or block on an event. If `Signal` records a promise that nothing ever
//! fulfils, the title stops at its first frame and the log says nothing, because a blocked thread does not
//! log. If `Signal` completes at once, the title runs — further, faster, and rendering nothing — and the log
//! says how many lists it submitted, which is a measurement we can act on. Between a hang that explains
//! itself and a run that explains itself, the run wins.
//!
//! The cost is honest and named: **eager completion removes back-pressure.** A real queue stops accepting
//! after some number of un-signalled frames; this one never does, so a title will happily queue a thousand
//! frames it will never see. When the submission path exists, the eager path becomes the tail of a real one,
//! and until then [`Queue::submitted`] is the number that says how far ahead of us the title is running.
//!
//! # The slot order
//!
//! Read from the header's `ID3D12CommandQueueVtbl` rather than remembered, in the same way the fence's was
//! corrected — see "A COM interface is a list of numbers" in `docs/knowledge.md`. Nineteen slots; the tile
//! methods (8, 9) are refused, the debug markers (11 to 13) accepted, and the interesting ones are 10
//! `ExecuteCommandLists`, 14 `Signal`, 15 `Wait`, 16 `GetTimestampFrequency`, 17 `GetClockCalibration` and 18
//! `GetDesc`.

use crate::{get_private_data, set_private_data_interface, set_name, set_private_data};
use kaicom::{self as com, Boxed, Header, HResult, Iid, Table};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// `IID_ID3D12CommandQueue` as the console's own layer records it — `0ec870a6-5d7e-4c22-8cfc-5baae07616ed`,
/// not the PC value.
pub const IID_QUEUE: Iid =
    com::guid(0x0ec8_70a6, 0x5d7e, 0x4c22, [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed]);

/// `D3D12_COMMAND_QUEUE_DESC`, sixteen bytes: type, priority, flags, node mask.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct QueueDesc {
    /// Which kind of queue: 0 direct, 1 compute, 2 copy, 3 to 5 video.
    pub kind: i32,
    /// The title's requested priority. Kept, not honoured: there is one queue family and no scheduler here
    /// to ask.
    pub priority: i32,
    /// `D3D12_COMMAND_QUEUE_FLAGS`; `REQUIRED_PRIORITY` is the one that expects `priority` to mean something.
    pub flags: u32,
    /// Multi-GPU node mask. This device reports one node, so anything but 1 is noted and ignored.
    pub node_mask: u32,
}

const _: () = assert!(core::mem::size_of::<QueueDesc>() == 16);

impl QueueDesc {
    /// The queue's kind in the title's words, for a log line. Worth having: a title that creates three
    /// queues of different kinds is telling us about its frame structure before it draws anything.
    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            0 => "direct",
            1 => "compute",
            2 => "copy",
            3 => "video-decode",
            4 => "video-encode",
            5 => "video-protect",
            _ => "unknown",
        }
    }
}

/// A queue. [`repr(C)]` for the same reason a fence needs it: the title reads offset 0.
#[repr(C)]
pub struct Queue {
    header: Header,
    device: *const Header,
    desc: QueueDesc,
    /// Command lists accepted. Every one of them was dropped, and this counter is how that is visible.
    submitted: AtomicU64,
    /// The origin for the timestamp counter below.
    start: Instant,
}

// SAFETY: the header is the first field, which is what the trait asks for.
unsafe impl Boxed for Queue {
    fn header(&mut self) -> &mut Header {
        &mut self.header
    }
}

const _: () = assert!(std::mem::offset_of!(Queue, header) == 0,
    "the vtable pointer is what the title reads first");

impl Queue {
    /// The descriptor it was created with, as the title wrote it.
    pub fn desc(&self) -> QueueDesc {
        self.desc
    }

    /// How many command lists have been handed to this queue.
    pub fn submitted(&self) -> u64 {
        self.submitted.load(Ordering::Relaxed)
    }

    /// How many references the title holds.
    pub fn refs(&self) -> u32 {
        self.header.refs()
    }

    /// Nanoseconds since this queue was created, which is both the "GPU" and the "CPU" timestamp: there is
    /// one clock here, and reporting two would be a claim about hardware this layer does not have.
    fn ticks(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

fn answers(iid: &Iid) -> bool {
    *iid == com::IID_UNKNOWN
        || *iid == crate::fence::IID_OBJECT
        || *iid == crate::fence::IID_PAGEABLE
        || *iid == crate::fence::IID_DEVICE_CHILD
        || *iid == IID_QUEUE
}

/// All nineteen slots of `ID3D12CommandQueue`.
pub static TABLE: Table<19> = Table([
    query_interface as *const (),
    com::add_ref as *const (),
    com::release_boxed::<Queue> as *const (),
    get_private_data as *const (),
    set_private_data as *const (),
    set_private_data_interface as *const (),
    set_name as *const (),
    get_device as *const (),
    update_tile_mappings as *const (),
    copy_tile_mappings as *const (),
    execute_command_lists as *const (),
    set_marker as *const (),
    begin_event as *const (),
    end_event as *const (),
    signal as *const (),
    wait as *const (),
    timestamp_frequency as *const (),
    clock_calibration as *const (),
    get_desc as *const (),
]);

/// Slot 0.
///
/// # Safety
///
/// `this` must be a [`Queue`] this layer created; `iid` and `out` live or null.
pub unsafe extern "system" fn query_interface(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract; a null identifier answers nothing.
    let known = unsafe { iid.as_ref() }.is_some_and(answers);
    if !known {
        // SAFETY: the caller's contract.
        if let Some(slot) = unsafe { out.as_mut() } {
            *slot = core::ptr::null();
        }
        return com::E_NOINTERFACE;
    }
    // SAFETY: the header belongs to one of our objects.
    unsafe { com::add_ref(this) };
    // SAFETY: the caller's contract.
    if let Some(slot) = unsafe { out.as_mut() } {
        *slot = this;
    }
    com::S_OK
}

/// Slot 7, `GetDevice`, delegated exactly as the fence delegates its own.
///
/// # Safety
///
/// `this` must be a [`Queue`] this layer created.
pub unsafe extern "system" fn get_device(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract.
    let device = unsafe { &*(this as *const Queue) }.device;
    if device.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: a device header, which is what slot 8 was called with.
    unsafe { crate::query_interface(device, iid, out) }
}

/// Slot 8, `UpdateTileMappings`. Refused by name: swizzled tile mapping is a console-and-Turing-era design
/// and this layer's answer to sparse memory is the pool, not a tile table.
///
/// # Safety
///
/// `this` must be a [`Queue`] this layer created. The arguments are not read.
pub unsafe extern "system" fn update_tile_mappings(_this: *const Header) -> HResult {
    com::E_NOTIMPL
}

/// Slot 9, `CopyTileMappings`. Refused with the same reasoning as slot 8.
///
/// # Safety
///
/// `this` must be a [`Queue`] this layer created. The arguments are not read.
pub unsafe extern "system" fn copy_tile_mappings(_this: *const Header) -> HResult {
    com::E_NOTIMPL
}

/// Slot 10, `ExecuteCommandLists`.
///
/// The lists are **not** read. Until there is something to do with them, dereferencing an array of object
/// pointers to learn nothing would only add a crash to a stub, so only the count is trusted and counted.
///
/// # Safety
///
/// `this` must be a [`Queue`] this layer created; `lists`, when `count` is non-zero, must be an array of
/// `count` command-list pointers.
pub unsafe extern "system" fn execute_command_lists(
    this: *const Header,
    count: u32,
    lists: *const *const c_void,
) -> HResult {
    if count != 0 && lists.is_null() {
        return com::E_INVALIDARG;
    }
    if count == 0 {
        return com::S_OK;
    }
    // SAFETY: the caller's contract — a live array of `count` entries, and only the count is used.
    let queue = unsafe { &*(this as *const Queue) };
    queue.submitted.fetch_add(u64::from(count), Ordering::Relaxed);
    com::S_OK
}

/// Slots 11 to 13, the debug markers. Accepted without reading their payload: they are annotations, the
/// title's own debug vocabulary, and a run must not depend on this layer understanding UTF-16 blobs.
///
/// # Safety
///
/// `this` must be a [`Queue`] this layer created. The payload is not read.
pub unsafe extern "system" fn set_marker(_this: *const Header, _meta: u32, _data: *const c_void) -> HResult {
    com::S_OK
}

/// Slot 12, `BeginEvent`. See [`set_marker`].
///
/// # Safety
///
/// As [`set_marker`].
pub unsafe extern "system" fn begin_event(
    _this: *const Header,
    _meta: u32,
    _data: *const c_void,
    _size: u32,
) -> HResult {
    com::S_OK
}

/// Slot 13, `EndEvent`. See [`set_marker`].
///
/// # Safety
///
/// As [`set_marker`].
pub unsafe extern "system" fn end_event(_this: *const Header) -> HResult {
    com::S_OK
}

/// Slot 14, `Signal` — the queue promising that a fence reaches a value once this much work is done.
///
/// The fence is completed through **its own vtable at byte offset `0x50`**, slot 10, rather than by assuming
/// the pointer is one of ours. That is the offset the reference layer uses for the same purpose against a
/// fence it did not create (`SIGNAL = 0x50`), and it means a fence from anywhere this layer did not build is
/// still completed instead of being refused.
///
/// # Safety
///
/// `this` must be a [`Queue`] this layer created; `fence` must be null or a live `ID3D12Fence`.
pub unsafe extern "system" fn signal(
    _this: *const Header,
    fence: *mut c_void,
    value: u64,
) -> HResult {
    if fence.is_null() {
        return com::E_INVALIDARG;
    }
    // SAFETY: the caller's contract — a COM object, whose first word is its table.
    let slot = unsafe { *(*fence.cast::<*const *const ()>()).add(10) };
    if slot.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: slot 10 of `ID3D12Fence` is `Signal(UINT64) -> HRESULT`, the order pinned by the header and by
    // the reference's eleven-entry stand-in.
    let complete: unsafe extern "system" fn(*mut c_void, u64) -> HResult =
        unsafe { core::mem::transmute(slot) };
    unsafe { complete(fence, value) }
}

/// Slot 15, `Wait` — the queue waiting until a fence reaches a value before running further work.
///
/// Returns at once. A queue with no pending work has nothing to wait for, which is the same reasoning that
/// makes [`signal`] complete immediately; both are the eager-queue decision, stated once in the module doc.
///
/// # Safety
///
/// `this` must be a [`Queue`] this layer created; `fence`, if not null, a live `ID3D12Fence`.
pub unsafe extern "system" fn wait(
    _this: *const Header,
    _fence: *mut c_void,
    _value: u64,
) -> HResult {
    com::S_OK
}

/// Slot 16, `GetTimestampFrequency`: ticks per second of the counter in slot 17.
///
/// One billion, because the counter in [`Queue::ticks`] is nanoseconds. The two are a pair and only make
/// sense together — a title divides one by the other — so the frequency is not a claim about a GPU clock and
/// the counter is not a claim about a CPU clock. They are one host clock, named consistently.
///
/// # Safety
///
/// `this` must be a [`Queue`] this layer created; `frequency` must be a live pointer (or null).
pub unsafe extern "system" fn timestamp_frequency(
    _this: *const Header,
    frequency: *mut u64,
) -> HResult {
    if frequency.is_null() {
        return com::E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    unsafe { *frequency = 1_000_000_000 };
    com::S_OK
}

/// Slot 17, `GetClockCalibration`.
///
/// Both timestamps are the same reading. On real hardware the point of this call is that the two clocks are
/// *not* the same and the title has to convert between them; reporting one clock under two names is the
/// honest version of what this layer has, and a title that calibrates gets a difference of zero rather than
/// a plausible fiction.
///
/// # Safety
///
/// `this` must be a [`Queue`] this layer created; both outputs must be live or null.
pub unsafe extern "system" fn clock_calibration(
    this: *const Header,
    gpu: *mut u64,
    cpu: *mut u64,
) -> HResult {
    if gpu.is_null() || cpu.is_null() {
        return com::E_INVALIDARG;
    }
    // SAFETY: the caller's contract.
    let now = unsafe { &*(this as *const Queue) }.ticks();
    // SAFETY: checked non-null above.
    unsafe {
        *gpu = now;
        *cpu = now;
    }
    com::S_OK
}

/// Slot 18, `GetDesc`: the descriptor the queue was created with, handed back.
///
/// # Safety
///
/// `this` must be a [`Queue`] this layer created; `desc` must be a live pointer to sixteen bytes (or null).
pub unsafe extern "system" fn get_desc(this: *const Header, desc: *mut QueueDesc) -> HResult {
    if desc.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: the caller's contract.
    let want = unsafe { &*(this as *const Queue) }.desc;
    // SAFETY: checked non-null; the type is the descriptor, so the size cannot disagree.
    unsafe { *desc = want };
    com::S_OK
}

/// Device slot 8, `CreateCommandQueue(pDesc, riid, ppCommandQueue)`.
///
/// A null descriptor is legal in D3D12 and means the defaults, which is what is built for it — a direct
/// queue. The values in a real descriptor are kept verbatim so that [`get_desc`] can hand them back and a
/// log can say which kinds of queue the title asked for.
///
/// # Safety
///
/// `out` must be a live pointer to a pointer (or null); `iid` live or null; `desc` null or a live
/// descriptor; `this`, when present, this layer's device.
pub unsafe extern "system" fn create_command_queue(
    this: *const Header,
    desc: *const QueueDesc,
    iid: *const Iid,
    out: *mut *mut c_void,
) -> HResult {
    if out.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: checked non-null above.
    let slot = unsafe { &mut *out };
    *slot = core::ptr::null_mut();
    let Some(want) = (unsafe { iid.as_ref() }) else {
        return com::E_POINTER;
    };
    if !answers(want) {
        return com::E_NOINTERFACE;
    }
    // SAFETY: the caller's contract — null means the defaults, which is what D3D12 says it means.
    let desc = if desc.is_null() { QueueDesc::default() } else { unsafe { *desc } };
    let queue = Box::new(Queue {
        header: Header::new(&TABLE, 0),
        device: this,
        desc,
        submitted: AtomicU64::new(0),
        start: Instant::now(),
    });
    let obj = Box::into_raw(queue);
    // SAFETY: the header belongs to the object we just made.
    unsafe { com::add_ref(obj as *const Header) };
    *slot = obj as *mut c_void;
    com::S_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fence::{self, Fence};

    fn device() -> *const Header {
        Box::leak(Box::new(Header::permanent(&crate::FUNCTIONS)))
    }

    struct QueueRef(*mut Queue);
    impl QueueRef {
        fn header(&self) -> *const Header {
            self.0 as *const Header
        }
        fn queue(&self) -> &Queue {
            unsafe { &*self.0 }
        }
    }
    impl Drop for QueueRef {
        fn drop(&mut self) {
            unsafe { com::release_boxed::<Queue>(self.0) };
        }
    }

    fn make(desc: Option<QueueDesc>) -> QueueRef {
        let mut out: *mut c_void = core::ptr::null_mut();
        let hr = unsafe {
            create_command_queue(
                device(),
                desc.as_ref().map_or(core::ptr::null(), core::ptr::from_ref),
                &IID_QUEUE,
                &mut out,
            )
        };
        assert_eq!(hr, com::S_OK, "creating a queue was refused");
        QueueRef(out as *mut Queue)
    }

    /// A real fence, created the way the device creates one.
    struct FenceRef(*mut Fence);
    impl FenceRef {
        fn raw(&self) -> *mut c_void {
            self.0 as *mut c_void
        }
        fn completed(&self) -> u64 {
            unsafe { &*self.0 }.completed()
        }
        fn armed(&self) -> usize {
            unsafe { &*self.0 }.waiting()
        }
    }
    impl Drop for FenceRef {
        fn drop(&mut self) {
            unsafe { com::release_boxed::<Fence>(self.0) };
        }
    }

    fn new_fence() -> FenceRef {
        let mut out: *mut c_void = core::ptr::null_mut();
        assert_eq!(
            unsafe { fence::create_fence(device(), 0, 0, &fence::IID_FENCE, &mut out) },
            com::S_OK
        );
        FenceRef(out as *mut Fence)
    }

    #[test]
    fn a_queue_keeps_the_descriptor_the_title_wrote() {
        let desc = QueueDesc { kind: 2, priority: 100, flags: 2, node_mask: 1 };
        let q = make(Some(desc));
        let mut got = QueueDesc::default();
        assert_eq!(unsafe { get_desc(q.header(), &mut got) }, com::S_OK);
        assert_eq!(got, desc, "the descriptor comes back as it went in");
        assert_eq!(got.kind_name(), "copy");
        assert_eq!(q.queue().refs(), 1);
    }

    #[test]
    fn a_null_descriptor_is_the_defaults_and_not_an_error() {
        let q = make(None);
        let mut got = QueueDesc { kind: 9, priority: 9, flags: 9, node_mask: 9 };
        assert_eq!(unsafe { get_desc(q.header(), &mut got) }, com::S_OK);
        assert_eq!(got.kind, 0, "a queue asked for without a descriptor is a direct queue");
        assert_eq!(got.kind_name(), "direct");
    }

    #[test]
    fn the_queue_signals_the_fence_through_its_own_table() {
        // The point of this test is the offset, not the plumbing: slot 10 at byte 0x50 is where a fence's
        // `Signal` lives, which is what lets the queue complete a fence it did not create.
        let q = make(None);
        let f = new_fence();
        assert_eq!(unsafe { signal(q.header(), f.raw(), 4) }, com::S_OK);
        assert_eq!(f.completed(), 4, "the fence advanced by the queue's call, not ours");
        assert_eq!(unsafe { signal(q.header(), core::ptr::null_mut(), 5) }, com::E_INVALIDARG);
    }

    #[test]
    fn a_signal_from_the_queue_discharges_a_waiters_block() {
        let q = make(None);
        let f = new_fence();
        assert_eq!(
            unsafe {
                fence::set_event_on_completion(f.0 as *const Header, 7, std::ptr::dangling_mut::<c_void>())
            },
            com::S_OK
        );
        assert_eq!(f.armed(), 1);
        assert_eq!(unsafe { signal(q.header(), f.raw(), 7) }, com::S_OK);
        assert_eq!(f.armed(), 0, "the eager queue released the wait it just satisfied");
    }

    #[test]
    fn submitted_work_is_counted_and_never_read() {
        let q = make(None);
        assert_eq!(unsafe { execute_command_lists(q.header(), 0, core::ptr::null()) }, com::S_OK);
        assert_eq!(q.queue().submitted(), 0, "nothing was asked, nothing was counted");
        // A non-zero count with no array is a title's bug, and the honest answer is a refusal.
        assert_eq!(
            unsafe { execute_command_lists(q.header(), 3, core::ptr::null()) },
            com::E_INVALIDARG
        );
        let lists = [core::ptr::null::<c_void>(); 2];
        assert_eq!(unsafe { execute_command_lists(q.header(), 2, lists.as_ptr()) }, com::S_OK);
        assert_eq!(q.queue().submitted(), 2, "counted, and dropped — which is what the counter is for");
    }

    #[test]
    fn the_timestamp_pair_agrees_with_itself() {
        let q = make(None);
        let mut freq = 0u64;
        assert_eq!(unsafe { timestamp_frequency(q.header(), &mut freq) }, com::S_OK);
        assert_eq!(freq, 1_000_000_000, "nanoseconds, because the counter is nanoseconds");
        let (mut gpu, mut cpu) = (0u64, 0u64);
        assert_eq!(unsafe { clock_calibration(q.header(), &mut gpu, &mut cpu) }, com::S_OK);
        assert_eq!(gpu, cpu, "one clock, reported under two names");
        let first = gpu;
        assert_eq!(unsafe { clock_calibration(q.header(), &mut gpu, &mut cpu) }, com::S_OK);
        assert!(gpu >= first, "and it does not run backwards");
        assert_eq!(unsafe { clock_calibration(q.header(), core::ptr::null_mut(), &mut cpu) }, com::E_INVALIDARG);
    }

    #[test]
    fn waiting_on_an_empty_queue_is_already_satisfied() {
        let q = make(None);
        let f = new_fence();
        assert_eq!(unsafe { wait(q.header(), f.raw(), 999) }, com::S_OK);
    }

    #[test]
    fn tiles_are_refused_by_name_and_markers_are_accepted() {
        let q = make(None);
        assert_eq!(unsafe { update_tile_mappings(q.header()) }, com::E_NOTIMPL);
        assert_eq!(unsafe { copy_tile_mappings(q.header()) }, com::E_NOTIMPL);
        assert_eq!(unsafe { set_marker(q.header(), 0, core::ptr::null()) }, com::S_OK);
        assert_eq!(unsafe { begin_event(q.header(), 0, core::ptr::null(), 0) }, com::S_OK);
        assert_eq!(unsafe { end_event(q.header()) }, com::S_OK);
    }

    #[test]
    fn the_queue_names_its_device_and_refuses_a_stranger() {
        let q = make(None);
        let mut got: *const Header = core::ptr::null();
        assert_eq!(unsafe { get_device(q.header(), &com::IID_UNKNOWN, &mut got) }, com::S_OK);
        assert!(!got.is_null());
        unsafe { com::add_ref(got) };
        let mut out: *mut c_void = std::ptr::dangling_mut::<c_void>();
        let stranger = com::guid(0x4242_4242, 0, 0, [0; 8]);
        assert_eq!(
            unsafe { create_command_queue(device(), core::ptr::null(), &stranger, &mut out) },
            com::E_NOINTERFACE
        );
        assert!(out.is_null(), "a refusal leaves no pointer behind");
    }

    #[test]
    fn the_table_is_the_nineteen_slot_interface_it_claims_to_be() {
        assert_eq!(TABLE.0.len(), 19);
        assert!(std::ptr::eq(TABLE.slot(2), com::release_boxed::<Queue> as *const ()));
        assert!(std::ptr::eq(TABLE.slot(7), get_device as *const ()));
        assert!(std::ptr::eq(TABLE.slot(10), execute_command_lists as *const ()));
        assert!(std::ptr::eq(TABLE.slot(14), signal as *const ()));
        assert!(std::ptr::eq(TABLE.slot(15), wait as *const ()));
        assert!(std::ptr::eq(TABLE.slot(16), timestamp_frequency as *const ()));
        assert!(std::ptr::eq(TABLE.slot(17), clock_calibration as *const ()));
        assert!(std::ptr::eq(TABLE.slot(18), get_desc as *const ()));
    }
}
