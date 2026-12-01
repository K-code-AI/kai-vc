//! The COM machinery every console graphics object is built on: a function table, a reference count,
//! and the answer to "are you this interface?".
//!
//! # Why this is its own crate
//!
//! The title does not call our functions by name after the device exists. It gets an object pointer,
//! reads the first word of it, and calls a slot in that table — for the device, the command queue, the
//! command list, every heap, buffer, root signature, pipeline state and fence it creates. That is one
//! mechanism repeated hundreds of times per frame, and getting it wrong is not a wrong value but a
//! jump to the wrong address. So it is written once, here, and tested — including from a foreign
//! Windows process, which is the only way to know the ABI really works rather than merely compiles.
//!
//! # The object layout
//!
//! A console D3D12 object starts with three words, and the second is not on the PC:
//!
//! ```text
//! 0x00  pointer to a table of function pointers
//! 0x08  a u32 of bookkeeping bits, observed all zero — the device index lives in its low bits
//! 0x0c  a u32 reference count
//! ```
//!
//! The extra u32 is why [`Header`] is spelled here instead of using a plain `*const ()` pair: an
//! object that is 8 bytes short is an object whose reference count the title writes over, or vice
//! versa. Pinned by `offset_of!` because a silent layout change here is memory corruption at a
//! distance.
//!
//! # Two lifetimes, because the title's objects are not all the same
//!
//! The device and the adapter exist once and live for the process; heaps and buffers are created by
//! the hundreds and dropped. [`Header::static_table`] serves the first — a `static` object whose
//! `Release` only decrements, which is what a one-of-a-kind object wants and what our inspiration for
//! this whole title does for everything. [`release_boxed`] serves the second: the count reaches zero
//! and the box is dropped. Both are here so a later module never has to choose between them by hand.
//!
//! # The rule that keeps the process alive
//!
//! None of these functions may panic. A panic cannot unwind through a caller that entered from
//! Windows, so it aborts the title's process instead; every path here is written to return an
//! `HRESULT` instead, including the ones handed a pointer that is not one of ours.

use std::sync::atomic::{AtomicU32, Ordering};

/// A Windows `HRESULT`.
pub type HResult = i32;

pub const S_OK: HResult = 0;
pub const S_FALSE: HResult = 1;
pub const E_NOTIMPL: HResult = 0x8000_4001_u32 as i32;
pub const E_NOINTERFACE: HResult = 0x8000_4002_u32 as i32;
pub const E_POINTER: HResult = 0x8000_4003_u32 as i32;
pub const E_INVALIDARG: HResult = 0x8007_0057_u32 as i32;
pub const E_OUTOFMEMORY: HResult = 0x8007_000E_u32 as i32;
/// What D3D and DXGI return for a missing item — an adapter, an output, private data.
pub const DXGI_NOT_FOUND: HResult = 0x887A_0002_u32 as i32;
/// …and when a caller's buffer is smaller than the data.
pub const DXGI_MORE_DATA: HResult = 0x887A_0003_u32 as i32;
/// …and the answer to "this interface, this feature, not on this hardware". The device's refusals use
/// it, which is what DXGI says for a thing it was never built to do.
pub const DXGI_UNSUPPORTED: HResult = 0x887A_0004_u32 as i32;
/// A host GPU gone from under us. Distinct from a bug: the layer's answer is to end the run the way
/// a console ends a title, not to keep drawing on a dead device.
pub const DXGI_DEVICE_REMOVED: HResult = 0x887A_0005_u32 as i32;

/// A COM interface identifier, in memory order.
pub type Iid = [u8; 16];

/// An identifier from the four fields its text form is written in.
pub const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> Iid {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6],
        d[7],
    ]
}

/// `IUnknown`, which every object answers for whether or not it was told to.
pub const IID_UNKNOWN: Iid = guid(0, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);

/// The identifier in the form a human compares against a log line.
pub fn guid_text(g: &Iid) -> String {
    let a = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
    let b = u16::from_le_bytes([g[4], g[5]]);
    let c = u16::from_le_bytes([g[6], g[7]]);
    let tail: String = g[8..].iter().map(|x| format!("{x:02x}")).collect();
    format!("{a:08x}-{b:04x}-{c:04x}-{}-{}", &tail[..4], &tail[4..])
}

/// A function table: the entries after the `Header`'s pointer, IUnknown's three slots first.
///
/// `N` is the number of slots, so a table that is one method short of what the interface has is a type
/// error at the definition rather than a wild jump when the title calls slot 41.
#[repr(transparent)]
pub struct Table<const N: usize>(pub [*const (); N]);

impl<const N: usize> Table<N> {
    /// The entry at `index`, or null if there is no such slot.
    ///
    /// The bound is the point: `N` is part of the type, so a table one method short of the interface
    /// it stands for is a definition-time error, and asking an object for slot 41 of a three-slot table
    /// answers null instead of whatever follows in memory. Calling that neighbour is how a wrong
    /// interface answer turns into a jump rather than an error code.
    pub fn slot(&self, index: usize) -> *const () {
        if index < N {
            self.0[index]
        } else {
            std::ptr::null()
        }
    }
}
// SAFETY: function addresses only, immutable after construction.
unsafe impl<const N: usize> Sync for Table<N> {}

/// What every object begins with. See the module comment for why the middle word exists.
#[repr(C)]
pub struct Header {
    table: *const *const (),
    /// Bookkeeping bits the title reads as part of the object. Zero unless a specific interface says
    /// otherwise; the device index lives in the low three bits.
    pub bits: u32,
    refs: AtomicU32,
}

const _: () = assert!(std::mem::size_of::<Header>() == 16);
const _: () = assert!(std::mem::offset_of!(Header, table) == 0x00);
const _: () = assert!(std::mem::offset_of!(Header, bits) == 0x08);
const _: () = assert!(std::mem::offset_of!(Header, refs) == 0x0c);

// SAFETY: the table is static and immutable and the count is atomic, which is all a shared object
// needs here. Nothing in `Header` is mutable state behind a `&`.
unsafe impl Sync for Header {}
// SAFETY: moving an object between threads changes nothing about its two fields, both of which are
// either a constant address or atomic.
unsafe impl Send for Header {}

impl Header {
    /// A header pointing at `table`, holding `refs` references.
    pub const fn new<const N: usize>(table: &'static Table<N>, refs: u32) -> Header {
        Header { table: table.0.as_ptr(), bits: 0, refs: AtomicU32::new(refs) }
    }

    /// A header for a one-of-a-kind object that is never destroyed.
    ///
    /// The count starts at **zero**, not one: it counts the title's references, and a creation call adds
    /// the one it hands out. Starting it at one would make every logged count one too high, and the one
    /// number anyone reads off a log is how many references the title is holding. `Release` stops at zero
    /// (see [`release`]), so a permanent object cannot be freed by releasing it too many times.
    pub const fn permanent<const N: usize>(table: &'static Table<N>) -> Header {
        Self::new(table, 0)
    }

    /// How many references the title holds right now. For logs and tests, never for a decision.
    pub fn refs(&self) -> u32 {
        self.refs.load(Ordering::Acquire)
    }

}

/// A header prints as the two things anyone reading a log wants: which table it is, and how many
/// references the title holds.
impl std::fmt::Debug for Header {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "com object {:p}, {} refs", self.table, self.refs())
    }
}

/// `IUnknown::AddRef`.
///
/// # Safety
///
/// `this` must point at a [`Header`] belonging to one of our objects, which is what every place that
/// hands a pointer to the title guarantees.
pub unsafe extern "system" fn add_ref(this: *const Header) -> u32 {
    // SAFETY: the caller's contract.
    let header = unsafe { &*this };
    header.refs.fetch_add(1, Ordering::AcqRel) + 1
}

/// `IUnknown::Release`, for objects that live forever.
///
/// The count never goes below zero: a title that releases one time too many is a bug we would rather
/// read about in a log than one that frees a `static`.
///
/// # Safety
///
/// As [`add_ref`].
pub unsafe extern "system" fn release(this: *const Header) -> u32 {
    // SAFETY: the caller's contract.
    let header = unsafe { &*this };
    let before = header.refs.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
    match before {
        Ok(n) => n.saturating_sub(1),
        Err(_) => 0,
    }
}

/// An object that owns its memory and must be freed when the title lets go.
///
/// # Safety
///
/// The implementor guarantees three things, all of them load-bearing:
///
/// 1. the [`Header`] is the *first* field, so `*mut Self` and `*mut Header` address the same thing;
/// 2. the header's table has `release_boxed::<Self>` in its slot 2, and nothing else does;
/// 3. the pointer reached us from `Box::into_raw` exactly once, and from no other allocator.
pub unsafe trait Boxed {
    /// Read the header of an object this trait is implemented for.
    fn header(&mut self) -> &mut Header;
}

/// `IUnknown::Release` for objects that own their memory: the count reaches zero, the box drops.
///
/// # Safety
///
/// As [`Boxed`]'s contract: the pointer must come from `Box::into_raw` for `T`, and slot 2 of its
/// table must name this function for that same `T`.
pub unsafe extern "system" fn release_boxed<T: Boxed>(this: *mut T) -> u32 {
    if this.is_null() {
        return 0;
    }
    // SAFETY: the caller's contract — a live `Box<T>` whose header is its first field.
    let header = unsafe { &mut *this }.header();
    let left = header.refs.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
    let left = match left {
        Ok(n) => n.saturating_sub(1),
        Err(_) => 0,
    };
    if left == 0 {
        // SAFETY: the contract says this address came from `Box::into_raw` and no other owner exists;
        // taking it back here is the only place it is freed.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

/// Whether `iid` names one of `known`, or `IUnknown`, which every object answers for.
///
/// A null identifier matches nothing, which is the safe direction: it leads to `E_NOINTERFACE` rather
/// than to a guess.
///
/// # Safety
///
/// `iid` must be null, or point at 16 readable bytes.
pub unsafe fn is(iid: *const Iid, known: &[Iid]) -> bool {
    // SAFETY: a null pointer is handled by `as_ref`; a non-null one is the caller's contract and we
    // only read 16 bytes of it.
    unsafe { iid.as_ref() }.is_some_and(|i| *i == IID_UNKNOWN || known.contains(i))
}

/// Hand the title a reference to `found`, or null and `E_NOINTERFACE`.
///
/// This is the one place that writes an out-pointer for an interface query, because the two ways to do
/// it wrong — forgetting the `AddRef`, or leaving the caller's pointer alone on failure — are both
/// silent. On failure the out pointer is always set to null.
///
/// # Safety
///
/// `out` must be writable room for one pointer. `found`, if present, must point at one of our objects.
pub unsafe fn answer(iid: *const Iid, found: Option<*const Header>, out: *mut *const Header) -> HResult {
    if out.is_null() {
        return E_POINTER;
    }
    match found {
        Some(object) => {
            // SAFETY: the caller's contract, and `found` only ever holds one of ours.
            unsafe { add_ref(object) };
            // SAFETY: checked non-null.
            unsafe { out.write(object) };
            S_OK
        }
        None => {
            // Named in the log, because "the title asked for an interface we do not have" is the single
            // most useful line there is, and it is only useful if it says which one.
            let name = unsafe { iid.as_ref() }.map(guid_text).unwrap_or_default();
            println!("com: no interface for {name}");
            // SAFETY: checked non-null.
            unsafe { out.write(std::ptr::null()) };
            E_NOINTERFACE
        }
    }
}

/// A two-slot table for tests and for the smallest object the probe hands out: `QueryInterface`,
/// `AddRef`, `Release`, in the order COM promises.
///
/// `QueryInterface` is the object's own, since only the object knows its interfaces; this one answers
/// for `IUnknown` and nothing else, which is enough to prove the calling convention.
///
/// # Safety
///
/// `this` must be one of our objects; `iid` and `out` follow [`answer`].
pub unsafe extern "system" fn probe_query(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // The probe answers for `IUnknown` and for nothing else, which is all the calling convention needs.
    // SAFETY: the caller's contract on `iid`, and `this` is one of ours.
    unsafe { answer(iid, if is(iid, &[]) { Some(this) } else { None }, out) }
}

/// The table the probe object uses. Public so the probe example does not have to invent its own and
/// risk proving nothing.
pub static PROBE_TABLE: Table<3> = Table([
    probe_query as *const (),
    add_ref as *const (),
    // The probe object is permanent, so a plain decrement: releasing it must not free a `static`.
    release as *const (),
]);

/// The object the Windows probe is handed. One per process, permanent, answering only for `IUnknown`.
pub static PROBE_OBJECT: Header = Header::permanent(&PROBE_TABLE);

/// Give the probe an object pointer, as a Windows caller would receive one from a creation call.
#[cfg(feature = "dll")]
#[unsafe(no_mangle)]
pub extern "win64" fn ComProbeCreate(out: *mut *const Header) -> HResult {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: checked non-null; the probe's own slot.
    unsafe { out.write(&PROBE_OBJECT) };
    // A creation call hands out one reference, and the probe releases it when it is done.
    // SAFETY: our own permanent object.
    unsafe { add_ref(&PROBE_OBJECT) };
    S_OK
}

/// The interface id the Windows probe asks for and must be refused by.
pub const IID_NOTHING: Iid = guid(0x1234_5678, 0x9abc, 0xdef0, [1, 2, 3, 4, 5, 6, 7, 8]);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_object_starts_with_the_three_words_the_title_reads() {
        let h = Header::permanent(&PROBE_TABLE);
        assert_eq!(h.refs(), 0, "the count is the title's references, and it holds none yet");
        assert_eq!(h.bits, 0, "the bookkeeping word starts clean");
    }

    #[test]
    fn a_table_shorter_than_the_ask_returns_null_rather_than_a_neighbor() {
        // Slot 41 of a three-slot table is not a method; it is whatever follows in memory, and calling
        // it is the failure mode this accessor exists to prevent.
        assert!(!PROBE_TABLE.slot(0).is_null());
        assert!(!PROBE_TABLE.slot(2).is_null());
        assert!(PROBE_TABLE.slot(3).is_null());
        assert!(PROBE_TABLE.slot(41).is_null());
    }

    #[test]
    fn references_go_up_and_down_and_never_below_zero() {
        let h = Header::new(&PROBE_TABLE, 1);
        // SAFETY: our own header.
        assert_eq!(unsafe { add_ref(&h) }, 2);
        // SAFETY: as above.
        assert_eq!(unsafe { release(&h) }, 1);
        // SAFETY: as above.
        assert_eq!(unsafe { release(&h) }, 0);
        // One release too many. A `static` must survive it; the log, not the free, is where this shows.
        // SAFETY: as above.
        assert_eq!(unsafe { release(&h) }, 0);
        assert_eq!(h.refs(), 0);
    }

    #[test]
    fn unknown_is_answered_for_without_being_listed() {
        let known = [guid(7, 0, 0, [0; 8])];
        // SAFETY: identifiers on the stack.
        assert!(unsafe { is(&IID_UNKNOWN, &known) });
        // SAFETY: as above.
        assert!(unsafe { is(&known[0], &known) });
        // SAFETY: as above.
        assert!(!unsafe { is(&IID_NOTHING, &known) });
        // SAFETY: null is the case under test.
        assert!(!unsafe { is(std::ptr::null(), &known) });
    }

    #[test]
    fn an_answer_adds_the_reference_and_a_refusal_nulls_the_callers_pointer() {
        let h = Header::new(&PROBE_TABLE, 1);
        let mut out: *const Header = std::ptr::without_provenance_mut(0x1);
        // SAFETY: our own header and slot.
        assert_eq!(unsafe { answer(&IID_UNKNOWN, Some(&h), &mut out) }, S_OK);
        assert_eq!(out, std::ptr::from_ref(&h));
        assert_eq!(h.refs(), 2, "and the caller's reference was taken");

        let mut out2: *const Header = std::ptr::without_provenance_mut(0x2);
        // SAFETY: as above.
        assert_eq!(unsafe { answer(&IID_NOTHING, None, &mut out2) }, E_NOINTERFACE);
        assert!(out2.is_null(), "a refusal must not leave a plausible pointer");

        // SAFETY: a null out pointer is the caller's error.
        assert_eq!(unsafe { answer(&IID_UNKNOWN, Some(&h), std::ptr::null_mut()) }, E_POINTER);
    }

    struct Leaky {
        header: Header,
    }

    static DROPS: AtomicU32 = AtomicU32::new(0);

    impl Drop for Leaky {
        fn drop(&mut self) {
            DROPS.fetch_add(1, Ordering::SeqCst);
        }
    }

    // SAFETY: `header` is the first field, the table below names `release_boxed::<Leaky>` in slot 2,
    // and the only pointer ever made is the `Box::into_raw` in the test.
    unsafe impl Boxed for Leaky {
        fn header(&mut self) -> &mut Header {
            &mut self.header
        }
    }

    extern "system" fn leaky_query(
        this: *mut Leaky,
        iid: *const Iid,
        out: *mut *const Header,
    ) -> HResult {
        // SAFETY: the caller's contract on `iid`; `this` is one of ours and its header is first.
        unsafe { answer(iid, if is(iid, &[]) { Some(this.cast()) } else { None }, out) }
    }

    static LEAKY_TABLE: Table<3> = Table([
        leaky_query as *const (),
        // `add_ref` takes a `*const Header`; a `*mut Leaky` addresses the same word, which is the
        // first-field guarantee above.
        add_ref as *const (),
        release_boxed::<Leaky> as *const (),
    ]);

    #[test]
    fn a_owned_object_drops_exactly_when_its_last_reference_goes() {
        let before = DROPS.load(Ordering::SeqCst);
        let mut obj = Box::new(Leaky { header: Header::new(&LEAKY_TABLE, 1) });
        // Pin it so its address is stable and the raw pointer is the only handle afterwards.
        let p: *mut Leaky = &mut *obj;
        std::mem::forget(obj);
        // SAFETY: the pointer came from the box above and slot 2 names `release_boxed::<Leaky>`.
        assert_eq!(unsafe { release_boxed(p) }, 0);
        assert_eq!(DROPS.load(Ordering::SeqCst), before + 1, "last release frees it");

        // A second object, released twice: once leaves it alive, the second frees it.
        let obj = Box::into_raw(Box::new(Leaky {
            header: Header::new(&LEAKY_TABLE, 2),
        }));
        // SAFETY: as above.
        assert_eq!(unsafe { release_boxed(obj) }, 1);
        assert_eq!(DROPS.load(Ordering::SeqCst), before + 1, "still one owner left");
        // SAFETY: as above.
        assert_eq!(unsafe { release_boxed(obj) }, 0);
        assert_eq!(DROPS.load(Ordering::SeqCst), before + 2);

        // SAFETY: null is the case under test; nothing is read or freed.
        assert_eq!(unsafe { release_boxed::<Leaky>(std::ptr::null_mut()) }, 0);
    }

    #[test]
    fn identifiers_print_the_way_a_log_is_read() {
        assert_eq!(guid_text(&IID_UNKNOWN), "00000000-0000-0000-c000-000000000046");
        assert_eq!(guid_text(&IID_NOTHING), "12345678-9abc-def0-0102-030405060708");
    }
}
