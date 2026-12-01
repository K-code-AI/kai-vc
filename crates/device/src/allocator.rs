//! `ID3D12CommandAllocator`: the arena a command list records into.
//!
//! Slot 9 of the device (`0x48` in the console's numbering), created as
//! `CreateCommandAllocator(type, riid, ppAllocator)`. Nothing about it touches the card: an allocator is CPU-side
//! bookkeeping, and the title cannot record a single command without one, so it is asked for moments after the
//! command queue we already answer.
//!
//! ## The table is longer than the header says, deliberately
//!
//! `d3d12.h` gives `ID3D12CommandAllocatorVtbl` **nine** slots, ending at `Reset`. The console's interface has at
//! least ten — the reference layer that runs this title serves slot 9 as an allocation callback and asserts its
//! table reaches `console_slots::ALLOCATOR` (10). A table built to the PC count would have the title index past
//! the end of our array on its first call to anything newer, and what it found there would be whatever `.rodata`
//! pointer happened to follow.
//!
//! So we build **twenty-four** and fill every slot we do not serve with one stub returning `E_NOTIMPL`. That one
//! stub is safe for signatures we cannot know because it **reads no arguments**: whatever the real method's
//! parameters are, the call cannot corrupt anything. The alternatives are worse — a longer table of nulls is a
//! jump to address zero, and a shorter table is a jump to a pointer from somewhere else entirely. Twenty-four is
//! the length the reference uses, which is the widest interface anything in this title has been seen to want.

use crate::{get_private_data, set_name, set_private_data, set_private_data_interface};
use kaicom::{self as com, Boxed, Header, HResult, Iid, Table};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

/// `IID_ID3D12CommandAllocator`. Unlike the fence, this one is not console-renumbered: `d3d12.h` defines
/// `6102dee4-af59-4b09-b999-b44d73f09b24` and the reference's allocator answers that same value.
pub const IID_ALLOCATOR: Iid =
    com::guid(0x6102_dee4, 0xaf59, 0x4b09, [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24]);

/// The command list type the allocator was made for, as the title's own number.
///
/// Recorded and reported, never validated. The PC numbering is 0 direct, 1 bundle, 2 compute, 3 copy, with the
/// console's video type beyond those, and inventing a ceiling here would refuse a type this console has that the
/// PC headers do not name — which is exactly how the fence's nine-slot layout would have looked if it had been
/// validated against the PC header rather than the running title.
pub const KIND_DIRECT: u32 = 0;

/// One allocator, as the title made it.
#[repr(C)]
pub struct Allocator {
    header: Header,
    /// The device that made this, so `GetDevice` can answer.
    device: *const Header,
    kind: u32,
    /// How many times the title has recycled it. Not needed to record anything; it is here because `Reset` is
    /// otherwise a call that pretends to do something, and a counter is the cheapest proof that it was reached.
    resets: AtomicU64,
}

// The header must be at offset zero, or `AddRef` on a `*const Header` bumps one word while our own `resets()`
// reads another — the failure that once showed up as `free(): invalid pointer` in an unrelated test.
const _: () = assert!(std::mem::offset_of!(Allocator, header) == 0);

// SAFETY: the assert above puts the header at offset zero, and `create_command_allocator` is the only place an
// `Allocator` is ever made, so a pointer the title holds is always a `Box` we can reclaim on the last release.
unsafe impl Boxed for Allocator {
    fn header(&mut self) -> &mut Header {
        &mut self.header
    }
}
// Twenty-four slots, the length the reference's allocator table has.
const _: () = assert!(crate::SLOTS >= 9, "the device must have a slot 9 to answer");

impl Allocator {
    /// The header, for a caller that has the object and needs to hand it to COM code.
    pub fn header(&self) -> *const Header {
        &self.header
    }

    /// The type this allocator records for.
    pub fn kind(&self) -> u32 {
        self.kind
    }

    /// Times the title has called `Reset`.
    pub fn resets(&self) -> u64 {
        self.resets.load(Ordering::Relaxed)
    }

    /// References the title holds.
    pub fn refs(&self) -> u32 {
        self.header.refs()
    }
}

fn answers(iid: &Iid) -> bool {
    *iid == com::IID_UNKNOWN
        || *iid == crate::fence::IID_OBJECT
        || *iid == crate::fence::IID_PAGEABLE
        || *iid == crate::fence::IID_DEVICE_CHILD
        || *iid == IID_ALLOCATOR
}

/// Every slot of the console's `ID3D12CommandAllocator`: the object methods, `GetDevice`, `Reset`, the console's
/// allocation callback at 9, and a documented refusal for 10 through 23.
pub static TABLE: Table<24> = Table([
    query_interface as *const (),
    com::add_ref as *const (),
    com::release_boxed::<Allocator> as *const (),
    get_private_data as *const (),
    set_private_data as *const (),
    set_private_data_interface as *const (),
    set_name as *const (),
    get_device as *const (),
    reset as *const (),
    allocation_callback as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
]);

/// Slot 0.
///
/// # Safety
///
/// `this` must be an [`Allocator`] this layer created; `iid` live or null; `out` room for a pointer or null.
pub unsafe extern "system" fn query_interface(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract.
    let want = unsafe { iid.as_ref() };
    let Some(want) = want else {
        return com::E_POINTER;
    };
    if !answers(want) {
        // SAFETY: the caller's contract. A refusal leaves nothing behind that could be used by mistake.
        if let Some(slot) = unsafe { out.as_mut() } {
            *slot = core::ptr::null();
        }
        return com::E_NOINTERFACE;
    }
    // SAFETY: the header belongs to one of our objects, which is what every place that hands a pointer out
    // guarantees.
    unsafe { com::add_ref(this) };
    // SAFETY: the caller's contract.
    if let Some(slot) = unsafe { out.as_mut() } {
        *slot = this;
    }
    com::S_OK
}

/// Slot 7, `GetDevice`: the object says which device made it, and the device takes the reference.
///
/// # Safety
///
/// `this` must be an [`Allocator`] this layer created; `iid` and `out` as on any `QueryInterface`.
pub unsafe extern "system" fn get_device(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract.
    let device = unsafe { &*(this as *const Allocator) }.device;
    if device.is_null() {
        // Reachable only when the caller was not a device — which is what a test does.
        return com::E_POINTER;
    }
    // SAFETY: the caller's contract; `query_interface` takes the reference on success.
    unsafe { crate::query_interface(device, iid, out) }
}

/// Slot 8, `Reset`: drop everything recorded and start over.
///
/// There is nothing to drop yet. A command list built on this allocator would have written its commands into
/// memory we do not hold, because no command list exists in this layer yet; when one does, this is the slot that
/// has to refuse while one of its lists is still open, and the refusal belongs to that change rather than being
/// guessed at now. Counting the call keeps it honest in the meantime.
///
/// # Safety
///
/// `this` must be an [`Allocator`] this layer created.
pub unsafe extern "system" fn reset(this: *const Header) -> HResult {
    // SAFETY: the caller's contract.
    unsafe { &*(this as *const Allocator) }.resets.fetch_add(1, Ordering::Relaxed);
    com::S_OK
}

/// Slot 9, the console's allocation callback. Accepted and dropped: the callback would tell its owner about
/// memory the allocator takes from a page pool, and we place nothing anywhere yet.
///
/// # Safety
///
/// `this` must be an [`Allocator`] this layer created. The remaining arguments belong to a signature we do not
/// serve and are never read.
pub unsafe extern "system" fn allocation_callback(
    _this: *const Header,
    _a: *const c_void,
    _b: *const c_void,
) -> HResult {
    com::S_OK
}

/// Slots 10 through 23: methods newer than anything this title has been seen to call.
///
/// Reads no arguments, so it is safe whatever the real signature is, and returns a failure the caller is obliged
/// to check. See the module's note on why the table is longer than the header's.
///
/// # Safety
///
/// `this` must be a header of some object we made, and nothing else: no argument is read.
pub unsafe extern "system" fn refused(_this: *const Header) -> HResult {
    com::E_NOTIMPL
}

/// Device slot 9, `CreateCommandAllocator(type, riid, ppAllocator)`.
///
/// # Safety
///
/// `iid` must be live or null; `out` must be room for one pointer, or null. `this`, when present, must be this
/// layer's device.
pub unsafe extern "system" fn create_command_allocator(
    this: *const Header,
    kind: u32,
    iid: *const Iid,
    out: *mut *mut c_void,
) -> HResult {
    if out.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: checked non-null above.
    let slot = unsafe { &mut *out };
    *slot = core::ptr::null_mut();
    // SAFETY: the caller's contract.
    let Some(want) = (unsafe { iid.as_ref() }) else {
        return com::E_POINTER;
    };
    if !answers(want) {
        return com::E_NOINTERFACE;
    }
    let allocator = Box::new(Allocator {
        header: Header::new(&TABLE, 0),
        device: this,
        kind,
        resets: AtomicU64::new(0),
    });
    let obj = Box::into_raw(allocator);
    // SAFETY: the header belongs to the object we just made.
    unsafe { com::add_ref(obj as *const Header) };
    *slot = obj as *mut c_void;
    com::S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> *const Header {
        Box::leak(Box::new(Header::permanent(&crate::FUNCTIONS)))
    }

    /// An owned allocator that frees the object, so a leak in the create path shows up as one here rather than
    /// silently in the next test.
    struct Owned(*mut Allocator);
    impl Owned {
        fn header(&self) -> *const Header {
            self.0 as *const Header
        }
        fn allocator(&self) -> &Allocator {
            // SAFETY: ours, and alive until Drop runs the final release.
            unsafe { &*self.0 }
        }
    }
    impl Drop for Owned {
        fn drop(&mut self) {
            // The vtable's own release, not `com::release`: that one only decrements and never frees, so
            // calling it here would leak the object while this helper's comment claimed it was reclaimed.
            // SAFETY: the pointer came from `Box::into_raw` in `create_*`, and this is the last reference.
            unsafe { com::release_boxed::<Allocator>(self.0) };
        }
    }

    fn make(kind: u32) -> Owned {
        make_on(device(), kind)
    }

    fn make_on(dev: *const Header, kind: u32) -> Owned {
        let mut out: *mut c_void = core::ptr::null_mut();
        // SAFETY: a device header we made above, and an out slot we own.
        let hr = unsafe { create_command_allocator(dev, kind, &IID_ALLOCATOR, &mut out) };
        assert_eq!(hr, com::S_OK, "creating an allocator for our own IID must succeed");
        assert!(!out.is_null());
        Owned(out.cast::<Allocator>())
    }

    #[test]
    fn the_table_is_longer_than_the_pc_header_because_the_console_is() {
        assert_eq!(TABLE.0.len(), 24, "the console's allocator interface is longer than nine slots");
        // Served slots, pinned by index the way the header orders them.
        let served = [
            (0, query_interface as *const ()),
            (1, com::add_ref as *const ()),
            (2, com::release_boxed::<Allocator> as *const ()),
            (7, get_device as *const ()),
            (8, reset as *const ()),
            (9, allocation_callback as *const ()),
        ];
        for (i, want) in served {
            assert_eq!(TABLE.0[i], want, "slot {i} is not the method the header puts there");
        }
        // Everything past the console's known ten is a refusal, not a null and not uninitialised.
        for (i, slot) in TABLE.0.iter().enumerate().skip(10) {
            assert_eq!(*slot, refused as *const (), "slot {i} should refuse, not crash");
        }
        assert_eq!(std::mem::offset_of!(Allocator, header), 0, "COM finds the header at offset zero");
    }

    #[test]
    fn a_refusal_answers_a_failure_rather_than_a_crash() {
        let a = make(KIND_DIRECT);
        // SAFETY: the stub reads no arguments, so a header is all it needs.
        let hr = unsafe {
            let slot: extern "system" fn(*const Header) -> HResult =
                std::mem::transmute(TABLE.0[23]);
            slot(a.header())
        };
        assert_eq!(hr, com::E_NOTIMPL, "a newer method must answer, not be jumped into blindly");
    }

    #[test]
    fn the_kind_the_title_asked_for_is_the_kind_we_report() {
        // 4 is the console's video type, which no PC header names as valid. Inventing a ceiling would refuse it.
        for kind in [KIND_DIRECT, 1, 2, 3, 4] {
            let a = make(kind);
            assert_eq!(a.allocator().kind(), kind);
            assert_eq!(a.allocator().refs(), 1, "the title holds exactly one reference");
            assert_eq!(a.allocator().resets(), 0);
        }
    }

    #[test]
    fn reset_is_counted_and_still_succeeds() {
        let a = make(KIND_DIRECT);
        for expected in 1..=3 {
            // SAFETY: ours.
            assert_eq!(unsafe { reset(a.header()) }, com::S_OK);
            assert_eq!(a.allocator().resets(), expected, "every Reset must be visible");
        }
    }

    #[test]
    fn the_identifier_set_a_device_child_has() {
        let a = make(KIND_DIRECT);
        for iid in [
            com::IID_UNKNOWN,
            crate::fence::IID_OBJECT,
            crate::fence::IID_PAGEABLE,
            crate::fence::IID_DEVICE_CHILD,
            IID_ALLOCATOR,
        ] {
            let mut got: *const Header = core::ptr::null();
            assert_eq!(
                unsafe { query_interface(a.header(), &iid, &mut got) },
                com::S_OK,
                "an allocator is also this interface"
            );
            assert_eq!(got, a.header(), "and the same object, not a new one");
            // SAFETY: the reference query_interface just took.
            unsafe { com::release(got) };
        }
        let mut got: *const Header = core::ptr::null();
        assert_eq!(
            unsafe { query_interface(a.header(), &com::IID_NOTHING, &mut got) },
            com::E_NOINTERFACE,
            "and nothing else"
        );
        assert!(got.is_null(), "a refusal must not leave a pointer behind");
    }

    #[test]
    fn a_creation_that_cannot_answer_leaves_nothing_behind() {
        let mut out: *mut c_void = &mut 1u8 as *mut u8 as *mut c_void;
        assert_eq!(
            unsafe { create_command_allocator(device(), 0, &com::IID_NOTHING, &mut out) },
            com::E_NOINTERFACE
        );
        assert!(out.is_null(), "the out slot must be cleared before the refusal is returned");
        assert_eq!(
            unsafe { create_command_allocator(core::ptr::null(), 0, &IID_ALLOCATOR, core::ptr::null_mut()) },
            com::E_POINTER,
            "no place to write the object is a pointer error, not a leak"
        );
    }

    #[test]
    fn the_object_its_made_from_is_the_one_get_device_returns() {
        // The device is a header of its own, sitting in the table of functions — so the comparison is with the
        // pointer the allocator was created through, not with the address of that table.
        let made_by = device();
        let a = make_on(made_by, KIND_DIRECT);
        let mut dev: *const Header = core::ptr::null();
        // SAFETY: ours, and `device()` is a live permanent header.
        assert_eq!(
            unsafe { get_device(a.header(), &com::IID_UNKNOWN, &mut dev) },
            com::S_OK,
            "the allocator knows the device that made it"
        );
        assert_eq!(dev, made_by, "…and it is the object it was made by, reference and all");
        // SAFETY: the reference GetDevice took.
        unsafe { com::release(dev) };
    }
}
