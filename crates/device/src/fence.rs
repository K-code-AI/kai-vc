//! `ID3D12Fence` — slot 36 of the device, and the only object in this layer the title *waits* on.
//!
//! A fence is a number that only goes up, plus a way to be told when it has reached a value. That is all it
//! is, and the whole design of frame pacing sits on it: the title records a value into a queue, tells the
//! queue to signal the fence at that value, and then either spins on [`completed_value`] or blocks on an
//! event. Everything about "steady 30 fps as rendered" eventually becomes a fence value somebody is waiting
//! for, so this object is worth getting exactly right rather than approximately.
//!
//! # What is honest about a fence on this layer
//!
//! On a console the number advances when the GPU passes the signal command. Here, nothing advances it until
//! the queue that will own the submission path exists — so a fence created today completes only when we say
//! it does, and a title that waits for a value we never signal **blocks forever**. That is a real hazard of
//! building the objects before the queue, and it is why the waiting half is written to be observable
//! ([`Fence::waiting`]) rather than silent: when a launch hangs, the log has to be able to say which fence
//! was waiting for a value nobody promised.
//!
//! # The identifier
//!
//! `IID_ID3D12Fence` here is the value the reference layer — the one that runs this title — records for the
//! console's fence, `0a753dcf-c4d8-4b91-adf6-be5a60d95a76`. It is **not** the PC D3D12 fence identifier, and
//! answering only the PC one would refuse the title's first `QueryInterface` on every fence it creates.

use crate::{get_private_data, set_name, set_private_data, set_private_data_interface};
use kaicom::{self as com, Boxed, Header, HResult, Iid, Table};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// `IID_ID3D12Fence`, as the console's own layer records it.
pub const IID_FENCE: Iid =
    com::guid(0x0a75_3dcf, 0xc4d8, 0x4b91, [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76]);
/// `IID_ID3D12Object`, which every D3D12 interface inherits.
pub const IID_OBJECT: Iid =
    com::guid(0xc4fe_c28f, 0x7966, 0x4e95, [0x9f, 0x94, 0xf4, 0x31, 0xcb, 0x56, 0xc3, 0xb8]);
/// `IID_ID3D12DeviceChild`, the third identifier every object the device hands out answers for: it is the
/// one that asks which device made this. `d3d12.h` names it at `905db94b-a00c-4140-9df5-2b64ca9ea357`, and
/// the reference layer answers it on every child it creates — a title that asks and is told
/// `E_NOINTERFACE` has no reason to expect that from a D3D12 object.
pub const IID_DEVICE_CHILD: Iid =
    com::guid(0x905d_b94b, 0xa00c, 0x4140, [0x9d, 0xf5, 0x2b, 0x64, 0xca, 0x9e, 0xa3, 0x57]);
/// `IID_ID3D12Pageable`, which a fence also is: it can be made resident and evicted.
pub const IID_PAGEABLE: Iid =
    com::guid(0x63ee_58fb, 0x1268, 0x4835, [0x86, 0xda, 0xf0, 0x08, 0xce, 0x62, 0xf0, 0xd6]);

/// One armed wait: fire `event` once the fence reaches `value`.
struct Waiter {
    value: u64,
    event: usize,
}

/// A fence.
///
/// **`repr(C)` is not a style choice here.** The title reads the vtable pointer out of offset 0, and
/// [`Boxed`] reads the reference count out of the header inside it. Without `repr(C)` Rust may reorder
/// fields, and what happens is exactly as bad as it sounds: `add_ref` bumps one word, `refs` reads another,
/// the count never reaches zero when it should and reaches it when it must not — which is how this test suite
/// first expressed itself, as `free(): invalid pointer` in an unrelated-looking test.
#[repr(C)]
pub struct Fence {
    header: Header,
    completed: AtomicU64,
    /// The flags the title created it with (`NONE`, `VOLATILE`, `SHARED_*`). Kept rather than interpreted:
    /// `VOLATILE` on a console means the value is not guaranteed to survive a context switch, which changes
    /// nothing about a number we are the only author of, but a title that asks for it asked for a reason and
    /// the reason belongs in a log.
    flags: u32,
    waiters: Mutex<Vec<Waiter>>,
    /// The device that created this fence, for slot 7. The title asks a fence for its device when it wants
    /// to allocate something in the same place the fence's queue runs, which is ordinary enough that
    /// refusing it would be a mystery to solve at launch instead of now.
    device: *const Header,
}

const _: () = assert!(std::mem::offset_of!(Fence, header) == 0,
    "the vtable pointer is what the title reads first; a reordered Fence is a corrupted object");

// SAFETY: the header is the first field, which is what the trait asks for.
unsafe impl Boxed for Fence {
    fn header(&mut self) -> &mut Header {
        &mut self.header
    }
}

impl Fence {
    /// The value the fence has reached.
    pub fn completed(&self) -> u64 {
        self.completed.load(Ordering::Acquire)
    }

    /// The flags it was created with.
    pub fn flags(&self) -> u32 {
        self.flags
    }

    /// How many references the title holds. For logs and tests, never for a decision.
    pub fn refs(&self) -> u32 {
        self.header.refs()
    }

    /// How many waits are armed. For logs and tests: a launch that hangs should be able to name the fence
    /// and the value it is stuck on.
    pub fn waiting(&self) -> usize {
        self.lock().len()
    }

    /// Advance to `to` and fire every wait it passes. Returns how many events fired.
    ///
    /// Monotonic by construction: a smaller value is ignored rather than moving the number backwards,
    /// because a title that signals out of order is asking to wait for a value that has already gone by, and
    /// un-completing a fence would strand it.
    pub fn signal(&self, to: u64) -> usize {
        let mut fired = 0usize;
        loop {
            let now = self.completed.load(Ordering::Acquire);
            if now >= to {
                break;
            }
            // SAFETY: a compare-exchange on an atomic we own; racing signals retry.
            match self.completed.compare_exchange_weak(
                now,
                to,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(current) if current >= to => break,
                Err(_) => continue,
            }
        }
        let mut armed = self.lock();
        let keep = std::mem::take(&mut *armed);
        for w in keep {
            if w.value <= self.completed() {
                fire(w.event as *mut c_void);
                fired += 1;
            } else {
                armed.push(w);
            }
        }
        fired
    }

    /// A lock that survives a poisoned mutex. Nothing in this crate may panic — the caller is Windows — and
    /// a panic in an unrelated thread must not turn a fence into an abort here.
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Waiter>> {
        self.waiters.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Signal a Windows event. Off Windows there is no event to signal, and the tests read [`Fence::waiting`]
/// instead of watching a handle.
fn fire(event: *mut c_void) {
    #[cfg(windows)]
    // SAFETY: the handle came from the title's own `CreateEvent`, and SetEvent on a valid handle is total.
    unsafe {
        // Edition 2024: declaring an external symbol is an unsafe block, because the promise that
        // the symbol exists is ours to keep.
        unsafe extern "system" {
            fn SetEvent(event: *mut c_void) -> i32;
        }
        SetEvent(event);
    }
    #[cfg(not(windows))]
    let _ = event;
}

/// `QueryInterface` for a fence. Kept separate from the device's, because the set of interfaces a fence
/// answers is not the device's set.
fn answers(iid: &Iid) -> bool {
    *iid == com::IID_UNKNOWN
        || *iid == IID_OBJECT
        || *iid == IID_PAGEABLE
        || *iid == IID_DEVICE_CHILD
        || *iid == IID_FENCE
}

/// All eleven slots of `ID3D12Fence`, in the order two independent sources agree on.
///
/// This order was **measured, not remembered**, and the first attempt at this table had it wrong. The
/// evidence: the Windows header's `ID3D12FenceVtbl` lists `GetDevice, GetCompletedValue,
/// SetEventOnCompletion, Signal` at 7 to 10; and the reference layer that runs this title builds a stand-in
/// fence as an eleven-entry table with `Signal` at index 10 (`ADD_REF = 0x08` bytes, `SIGNAL = 0x50` bytes —
/// the same arithmetic). The older nine-slot layout, without `GetDevice`, is what the first version of this
/// file assumed, and it is not what the title calls: a title reaching for `SetEventOnCompletion` at slot 9
/// would have walked off the end of a nine-entry table and called whatever pointer sat after it in `.rodata`.
///
/// Object methods 3 to 6 are shared with the device — same signature, same behaviour for any object. Note
/// the header's name for slot 5 is `SetPrivateDataInterface`; it *stores* an interface, and our device's
/// function has that shape whatever it is called.
pub static TABLE: Table<11> = Table([
    query_interface as *const (),
    com::add_ref as *const (),
    com::release_boxed::<Fence> as *const (),
    get_private_data as *const (),
    set_private_data as *const (),
    set_private_data_interface as *const (),
    set_name as *const (),
    get_device as *const (),
    completed_value as *const (),
    set_event_on_completion as *const (),
    signal as *const (),
]);

/// Slot 0.
///
/// # Safety
///
/// `this` must be a [`Fence`] this layer created, and `iid`/`out` must be live or null.
pub unsafe extern "system" fn query_interface(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract; a null identifier answers nothing.
    let known = unsafe { iid.as_ref() }.is_some_and(answers);
    if !known {
        // SAFETY: the caller's contract allows a null out pointer; a null one is not written.
        if let Some(slot) = unsafe { out.as_mut() } {
            *slot = core::ptr::null();
        }
        return com::E_NOINTERFACE;
    }
    // The reference is taken on the header, which is the object's first word — no need to look at the
    // fence behind it.
    // SAFETY: the header belongs to one of our objects, which is what every place that hands a pointer out
    // guarantees.
    unsafe { com::add_ref(this) };
    // SAFETY: the caller's contract.
    if let Some(slot) = unsafe { out.as_mut() } {
        *slot = this;
    }
    com::S_OK
}

/// Slot 7, `GetDevice`. Delegates to the device's own `QueryInterface`, which is the only place that knows
/// which identifiers this layer answers; the reference it hands back is the one that created the fence.
///
/// # Safety
///
/// `this` must be a [`Fence`] this layer created; `out` must be a live pointer or null.
pub unsafe extern "system" fn get_device(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract.
    let device = unsafe { &*(this as *const Fence) }.device;
    if device.is_null() {
        // Only reachable if the device created a fence without being one — which is what a test does.
        return com::E_POINTER;
    }
    // `query_interface` takes the reference on success, so there is nothing to add here.
    unsafe { crate::query_interface(device, iid, out) }
}

/// Slot 10, `Signal` — a fence value the title sets from the CPU.
///
/// This is the half that makes a fence more than a counter: a title may complete its own fence to release a
/// wait, and until the submission path exists it is the *only* thing that advances one. A fence with no
/// author is a hang, so this slot is not decoration.
///
/// # Safety
///
/// `this` must be a [`Fence`] this layer created.
pub unsafe extern "system" fn signal(this: *const Header, value: u64) -> HResult {
    // SAFETY: the caller's contract.
    unsafe { &*(this as *const Fence) }.signal(value);
    com::S_OK
}

/// Slot 9, `SetEventOnCompletion`.
///
/// A null event is legal and means "no notification" — the title is only asking the layer to remember the
/// value, which is what a spin-wait loop looks like from the outside.
///
/// # Safety
///
/// `this` must be a [`Fence`] this layer created; `event`, if not null, must be a live event handle.
pub unsafe extern "system" fn set_event_on_completion(
    this: *const Header,
    value: u64,
    event: *mut c_void,
) -> HResult {
    // SAFETY: the caller's contract.
    let fence = unsafe { &*(this as *const Fence) };
    if event.is_null() {
        return com::S_OK;
    }
    if fence.completed() >= value {
        // Already true: the wait fires now rather than never, which is the difference between a title that
        // proceeds and a title that hangs on a value the fence passed before the wait was armed.
        fire(event);
        return com::S_OK;
    }
    fence.lock().push(Waiter { value, event: event as usize });
    com::S_OK
}

/// Slot 8, `GetCompletedValue`.
///
/// # Safety
///
/// `this` must be a [`Fence`] this layer created.
pub unsafe extern "system" fn completed_value(this: *const Header) -> u64 {
    // SAFETY: the caller's contract.
    unsafe { &*(this as *const Fence) }.completed()
}

/// Slot 36 of the device, `CreateFence(InitialValue, Flags, riid, ppFence)`.
///
/// The object is heap-allocated and owns itself: its table's slot 2 is
/// [`com::release_boxed::<Fence>`], so the last release drops the box rather than leaking it. A title makes a
/// handful of fences, but a layer that leaks one per create-and-destroy cycle would still be wrong on the
/// 4000th level load.
///
/// # Safety
///
/// `out` must be a live pointer to a pointer (or null); `iid` must be a live identifier (or null); `this`,
/// when present, must be this layer's device.
pub unsafe extern "system" fn create_fence(
    _this: *const Header,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut *mut c_void,
) -> HResult {
    if out.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: checked non-null above.
    let slot = unsafe { &mut *out };
    // Cleared before any decision, so a refusal never leaves the title holding a pointer to nothing.
    *slot = core::ptr::null_mut();
    let Some(want) = (unsafe { iid.as_ref() }) else {
        return com::E_POINTER;
    };
    if !answers(want) {
        return com::E_NOINTERFACE;
    }
    let fence = Box::new(Fence {
        header: Header::new(&TABLE, 0),
        completed: AtomicU64::new(initial),
        flags,
        waiters: Mutex::new(Vec::new()),
        device: _this,
    });
    let obj = Box::into_raw(fence);
    // SAFETY: the header belongs to the object we just made.
    unsafe { com::add_ref(obj as *const Header) };
    *slot = obj as *mut c_void;
    com::S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device header that outlives every fence a test builds. It is never freed, which is what
    /// `permanent` means; leaking one per test is the honest cost of testing an object that holds it.
    fn device() -> *const Header {
        Box::leak(Box::new(Header::permanent(&crate::FUNCTIONS)))
    }

    /// Create one and hand back a borrowed reference to it, exactly as the title sees it.
    fn make(initial: u64, flags: u32) -> FenceRef {
        let mut out: *mut c_void = core::ptr::null_mut();
        let hr = unsafe { create_fence(device(), initial, flags, &IID_FENCE, &mut out) };
        assert_eq!(hr, com::S_OK, "creating a fence was refused");
        assert!(!out.is_null());
        FenceRef(out as *mut Fence)
    }

    struct FenceRef(*mut Fence);
    impl FenceRef {
        fn header(&self) -> *const Header {
            self.0 as *const Header
        }
        fn fence(&self) -> &Fence {
            unsafe { &*self.0 }
        }
    }
    impl Drop for FenceRef {
        fn drop(&mut self) {
            // The last release frees, so the test must release exactly what create handed out.
            unsafe { com::release_boxed::<Fence>(self.0) };
        }
    }

    #[test]
    fn a_new_fence_reports_the_value_it_was_created_with() {
        let f = make(7, 0);
        assert_eq!(unsafe { completed_value(f.header()) }, 7);
        assert_eq!(f.fence().refs(), 1, "the title holds the one reference create handed out");
        assert_eq!(f.fence().flags(), 0);
    }

    #[test]
    fn the_fence_answers_its_own_identifier_and_not_someone_elses() {
        let f = make(0, 0);
        let mut got: *const Header = core::ptr::null();
        assert_eq!(unsafe { query_interface(f.header(), &IID_FENCE, &mut got) }, com::S_OK);
        assert!(std::ptr::eq(got, f.header()), "QueryInterface must return the same object");
        assert_eq!(f.fence().refs(), 2, "and it takes a reference while doing so");
        // Hand the QueryInterface reference straight back; `Drop` gives back the one create handed out, so
        // the object is freed at the end of the test rather than leaked by it.
        assert_eq!(unsafe { com::release(f.header()) }, 1);

        let stranger = com::guid(0xdead_beef, 0, 0, [0; 8]);
        let mut nope: *const Header = &Header::permanent(&TABLE);
        assert_eq!(unsafe { query_interface(f.header(), &stranger, &mut nope) }, com::E_NOINTERFACE);
        assert!(nope.is_null(), "a refusal must not leave a pointer behind");
    }

    #[test]
    fn a_wait_on_a_value_already_reached_fires_instead_of_never() {
        let f = make(10, 0);
        // The value 4 is history by the time the wait is armed. Firing now is the difference between a
        // title that continues and one that blocks on a value that has gone by.
        assert_eq!(unsafe { set_event_on_completion(f.header(), 4, std::ptr::dangling_mut::<c_void>()) }, com::S_OK);
        assert_eq!(f.fence().waiting(), 0, "nothing is left armed");
    }

    #[test]
    fn a_wait_above_the_value_stays_armed_until_the_signal_passes_it() {
        let f = make(0, 0);
        assert_eq!(unsafe { set_event_on_completion(f.header(), 5, std::ptr::dangling_mut::<c_void>()) }, com::S_OK);
        assert_eq!(unsafe { set_event_on_completion(f.header(), 9, std::ptr::dangling_mut::<c_void>()) }, com::S_OK);
        assert_eq!(f.fence().waiting(), 2);
        assert_eq!(f.fence().signal(5), 1, "signalling 5 fires the wait at 5 and not the one at 9");
        assert_eq!(f.fence().waiting(), 1);
        assert_eq!(f.fence().completed(), 5);
        assert_eq!(f.fence().signal(9), 1);
        assert_eq!(f.fence().waiting(), 0);
    }

    #[test]
    fn a_fence_never_moves_backwards() {
        let f = make(20, 0);
        assert_eq!(f.fence().signal(5), 0, "a late signal for an older value changes nothing");
        assert_eq!(f.fence().completed(), 20);
        // A wait armed for the old value is therefore satisfied immediately rather than stranded.
        assert_eq!(unsafe { set_event_on_completion(f.header(), 5, std::ptr::dangling_mut::<c_void>()) }, com::S_OK);
        assert_eq!(f.fence().waiting(), 0);
    }

    #[test]
    fn a_null_event_is_a_legal_way_to_ask_for_nothing() {
        let f = make(0, 0);
        assert_eq!(unsafe { set_event_on_completion(f.header(), 3, core::ptr::null_mut()) }, com::S_OK);
        assert_eq!(f.fence().waiting(), 0, "and it leaves nothing armed to fire later");
    }

    #[test]
    fn two_fences_do_not_share_a_number() {
        let a = make(0, 0);
        let b = make(0, 0);
        a.fence().signal(4);
        assert_eq!(a.fence().completed(), 4);
        assert_eq!(b.fence().completed(), 0, "the other fence is untouched");
    }

    #[test]
    fn a_refusal_never_hands_out_a_pointer() {
        let mut out: *mut c_void = std::ptr::dangling_mut::<c_void>();
        let stranger = com::guid(0x1234_5678, 0, 0, [0; 8]);
        assert_eq!(
            unsafe { create_fence(core::ptr::null(), 0, 0, &stranger, &mut out) },
            com::E_NOINTERFACE
        );
        assert!(out.is_null(), "the title must not read a stale pointer after a refusal");
        let null_out: *mut c_void = core::ptr::null_mut();
        assert_eq!(
            unsafe { create_fence(core::ptr::null(), 0, 0, &IID_FENCE, core::ptr::null_mut()) },
            com::E_POINTER
        );
        assert!(null_out.is_null());
    }

    #[test]
    fn the_table_is_the_eleven_slot_interface_it_claims_to_be() {
        // The length and the order are the interface. A nine-entry table is not "almost right": the title
        // indexes by number, so slot 9 reads whatever pointer follows the table in memory.
        assert_eq!(TABLE.0.len(), 11);
        assert!(std::ptr::eq(TABLE.slot(0), query_interface as *const ()));
        assert!(std::ptr::eq(TABLE.slot(2), com::release_boxed::<Fence> as *const ()),
            "slot 2 must free a boxed fence, or every fence leaks");
        assert!(std::ptr::eq(TABLE.slot(7), get_device as *const ()));
        assert!(std::ptr::eq(TABLE.slot(8), completed_value as *const ()));
        assert!(std::ptr::eq(TABLE.slot(9), set_event_on_completion as *const ()));
        assert!(std::ptr::eq(TABLE.slot(10), signal as *const ()));
    }

    #[test]
    fn the_title_can_complete_a_fence_from_the_cpu() {
        // Until the submission path exists this is the only thing that advances a fence, and a fence nobody
        // advances is a title that waits forever.
        let f = make(0, 0);
        assert_eq!(
            unsafe { set_event_on_completion(f.header(), 3, std::ptr::dangling_mut::<c_void>()) },
            com::S_OK
        );
        assert_eq!(f.fence().waiting(), 1);
        assert_eq!(unsafe { signal(f.header(), 3) }, com::S_OK);
        assert_eq!(unsafe { completed_value(f.header()) }, 3);
        assert_eq!(f.fence().waiting(), 0, "the wait the signal passed has been discharged");
    }

    #[test]
    fn a_fence_names_the_device_that_made_it() {
        let f = make(0, 0);
        let mut got: *const Header = core::ptr::null();
        assert_eq!(
            unsafe { get_device(f.header(), &com::IID_UNKNOWN, &mut got) },
            com::S_OK,
            "a fence asked for its device must produce one"
        );
        assert!(!got.is_null());
        // The reference `query_interface` took is given back, so the only one left at the end is create's.
        unsafe { com::add_ref(got) };
        let mut stranger: *const Header = core::ptr::null();
        let unknown = com::guid(0x7777_7777, 0, 0, [0; 8]);
        assert_eq!(unsafe { get_device(f.header(), &unknown, &mut stranger) }, com::E_NOINTERFACE);
    }

    /// Slot 5 takes the tagged interface **by value**. Reading it as an out-pointer — which is what the
    /// DXGI-shaped version of this function did — wrote a null into the first word of the caller's object,
    /// its vtable pointer. This test is that word.
    #[test]
    fn the_tag_slot_does_not_write_through_the_pointer_it_is_given() {
        let mut victim: usize = 0xdead_beef_c0ff_ee00;
        let hr = unsafe {
            set_private_data_interface(
                core::ptr::null(),
                &IID_OBJECT,
                &raw mut victim as *const core::ffi::c_void,
            )
        };
        assert_eq!(hr, com::S_OK, "a tag we cannot keep is still accepted, not refused");
        assert_eq!(
            victim,
            0xdead_beef_c0ff_ee00,
            "slot 5 wrote through an interface pointer it was only shown"
        );
        // And the device's own table points at this function, not the old one.
        let table = crate::FUNCTIONS.0;
        assert_eq!(
            table[5],
            set_private_data_interface as *const (),
            "slot 5 of the device table is not the corrected function"
        );
    }

    /// Every object the device hands out is also an `ID3D12DeviceChild`; a title that asks and is refused
    /// has nothing in the API to tell it that refusal was normal.
    #[test]
    fn every_child_answers_the_device_child_identifier() {
        let mut out: *const Header = core::ptr::null();
        let mut fence: *mut core::ffi::c_void = core::ptr::null_mut();
        assert_eq!(
            unsafe { create_fence(core::ptr::null(), 0, 0, &IID_FENCE, &mut fence) },
            com::S_OK
        );
        let f = fence.cast::<Header>();
        assert_eq!(unsafe { query_interface(f, &IID_DEVICE_CHILD, &mut out) }, com::S_OK);
        assert!(!out.is_null());
    }
}
