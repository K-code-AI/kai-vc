//! `ID3D12DescriptorHeap` — device slot 14, and the first object in this layer that owns memory the title
//! writes into.
//!
//! # What a descriptor heap is here
//!
//! On PC a descriptor heap is a slab the driver lays out in a private format, and a handle is an index into
//! it. Here it is **a host allocation and a pointer into it**, which is the same decision the whole layer
//! makes: the card reads host memory, so a handle can be an address and the title's writes into a descriptor
//! can be seen without a copy. That is the design's premise applied to the one object where descriptors live.
//!
//! The stride comes from device slot 15 ([`crate::descriptor_increment`]) — the console's `[32, 16, 128, 128]`
//! — and it has to, because the title computes `handle + n * increment` with the number slot 15 gave it. A
//! heap laid out with PC's `32, 64, 32, 32` would put every descriptor the title wrote somewhere else, and
//! the symptom would be a wrong-looking frame rather than a failed call.
//!
//! # What is claimed and what is not
//!
//! A shader-visible heap reports its GPU handle as **the same address as its CPU handle**, because in this
//! design a graphics address is a CPU address — which is what `D3D12ConfigureVirtualMemoryX` tells the title.
//! What is *not* true yet is that this memory sits inside the pool, so the card cannot actually read it until
//! it does; the honest statement is that the two handles agree by construction and the backing will move into
//! the pool with the submission path. A heap that is not shader-visible reports a GPU handle of zero, because
//! there is no such thing as reading it from the card.
//!
//! # The return convention, since it is easy to get wrong
//!
//! `GetCPUDescriptorHandleForHeapStart` returns a struct, and the Windows C header on this machine declares
//! it as `D3D12_CPU_DESCRIPTOR_HANDLE *(STDMETHODCALLTYPE *)(This, D3D12_CPU_DESCRIPTOR_HANDLE *__ret)` — a
//! hidden out-pointer. That is how widl renders a `[retval]` struct in C; it is **not** what the title's
//! compiler emitted. Microsoft's x64 ABI returns a struct of one eight-byte field in `RAX`, and Rust's
//! `extern "system"` does the same thing under both ABIs for a `#[repr(C)]` newtype of `usize`, so the
//! by-value form below is the one that cannot disagree with the caller. Writing it as an out-parameter would
//! have been a silent mismatch: the title would read uninitialised `RAX` as a pointer.

use crate::{descriptor_increment, get_private_data, set_private_data_interface, set_name, set_private_data};
use std::collections::BTreeMap;
use std::sync::{OnceLock, RwLock};
use kaicom::{self as com, Boxed, Header, HResult, Iid, Table};
use std::ffi::c_void;

/// `IID_ID3D12DescriptorHeap` as the console's own layer records it: `8efb471d-616c-4f49-90f7-127bb763fa51`,
/// which is not the PC interface's identifier.
pub const IID_HEAP: Iid =
    com::guid(0x8efb_471d, 0x616c, 0x4f49, [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51]);

/// The one flag that changes what this object does: the heap may be read by the card.
pub const FLAG_SHADER_VISIBLE: u32 = 1;

/// A refuse ceiling. A descriptor heap is host memory, and a title asking for more than a gigabyte of
/// descriptors is either a bug in its arithmetic or a heap that belongs in the pool with the rest of the
/// frame's data. Refusing keeps the log readable; allocating it would trade a visible failure for the
/// allocator's.
const MAX_HEAP_BYTES: usize = 1 << 30;

/// `D3D12_DESCRIPTOR_HEAP_DESC`: type, count, flags, node mask — sixteen bytes.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HeapDesc {
    /// 0 constant buffer view, 1 sampler, 2 shader resource (UAV), 3 render target/depth stencil.
    pub kind: u32,
    /// How many descriptors the title intends to make.
    pub num_descriptors: u32,
    /// [`FLAG_SHADER_VISIBLE`] is the one that matters.
    pub flags: u32,
    /// Multi-GPU node mask; this device has one node.
    pub node_mask: u32,
}

const _: () = assert!(core::mem::size_of::<HeapDesc>() == 16);

/// `D3D12_CPU_DESCRIPTOR_HANDLE` — one machine word, returned by value.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CpuHandle(pub usize);

/// `D3D12_GPU_DESCRIPTOR_HANDLE` — one word, returned by value, for the same reason as [`CpuHandle`].
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GpuHandle(pub u64);

const _: () = assert!(core::mem::size_of::<CpuHandle>() == 8);
const _: () = assert!(core::mem::size_of::<GpuHandle>() == 8);

/// A descriptor heap.
#[repr(C)]
pub struct Heap {
    header: Header,
    device: *const Header,
    desc: HeapDesc,
    /// The stride slot 15 published for this kind, kept so the arithmetic below and the answer the title got
    /// cannot drift apart.
    increment: u32,
    /// The descriptors themselves. Never resized: the title holds pointers into it.
    memory: Vec<u8>,
}

/// Where the live descriptor heaps are, so a handle can be traced back to the heap it belongs to.
///
/// A descriptor handle is an address, and an address on its own says nothing: not which heap, not what kind,
/// not whether it is even inside one. Every call in [`crate::descriptors`] asks this map before it writes, and
/// a handle it cannot place is refused. That is the difference between a layer that notices a title's stray
/// pointer and one that quietly builds a binding out of it — and, with a table keyed by handle, the difference
/// between a bounded record set and one that grows without limit on a bug.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// The first byte of the heap's memory, which is also the handle `GetCPUDescriptorHandleForHeapStart`
    /// returns for it.
    pub base: usize,
    /// Bytes in the heap, so the end of a valid range is knowable rather than assumed.
    pub len: usize,
    /// 0 constant buffer, 1 sampler, 2 shader resource and unordered access, 3 render target and depth.
    pub kind: u32,
    /// The stride slot 15 published for that kind, which is what the title strides by.
    pub increment: u32,
}

fn spans() -> &'static RwLock<BTreeMap<usize, Span>> {
    static SPANS: OnceLock<RwLock<BTreeMap<usize, Span>>> = OnceLock::new();
    SPANS.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// The heap containing `handle`, if any.
///
/// A read lock, not a mutex: this is asked on every descriptor the title creates, and the set of heaps changes
/// only when one is made or released.
pub fn locate(handle: u64) -> Option<Span> {
    let at = usize::try_from(handle).ok()?;
    let table = spans().read().unwrap_or_else(|p| p.into_inner());
    let (_, span) = table.range(..=at).next_back()?;
    // Subtraction cannot underflow: `range(..=at)` guarantees `base <= at`.
    (at - span.base < span.len).then_some(*span)
}

/// How many heaps are live, which is how a test says a heap was withdrawn rather than assuming it.
pub fn live() -> usize {
    spans().read().unwrap_or_else(|p| p.into_inner()).len()
}

fn register(span: Span) {
    spans().write().unwrap_or_else(|p| p.into_inner()).insert(span.base, span);
}

fn withdraw(base: usize) {
    spans().write().unwrap_or_else(|p| p.into_inner()).remove(&base);
}

// A heap's records and its span both describe memory this object owns, so both go when it does. A record left
// behind a freed heap is a binding whose key is an address the allocator will hand to the next heap, and the
// title would get a descriptor it never asked for.
impl Drop for Heap {
    fn drop(&mut self) {
        let base = self.memory.as_ptr() as usize;
        withdraw(base);
        crate::descriptors::withdraw(base, self.memory.len());
    }
}

// SAFETY: the header is the first field, which is what the trait asks for.
unsafe impl Boxed for Heap {
    fn header(&mut self) -> &mut Header {
        &mut self.header
    }
}

const _: () = assert!(std::mem::offset_of!(Heap, header) == 0,
    "the vtable pointer is what the title reads first");

impl Heap {
    /// The descriptor it was created with.
    pub fn desc(&self) -> HeapDesc {
        self.desc
    }

    /// The stride in force for this heap.
    pub fn increment(&self) -> u32 {
        self.increment
    }

    /// How many bytes of descriptors this heap owns: `count × stride`, which is the promise the title's
    /// `handle + n * increment` arithmetic relies on.
    pub fn bytes(&self) -> usize {
        self.memory.len()
    }

    /// Whether the card is allowed to read it.
    pub fn shader_visible(&self) -> bool {
        self.desc.flags & FLAG_SHADER_VISIBLE != 0
    }

    /// The first CPU handle, which is the allocation's address.
    pub fn cpu_start(&self) -> CpuHandle {
        CpuHandle(self.memory.as_ptr() as usize)
    }

    /// The first GPU handle: the same address for a shader-visible heap, zero for one the card cannot read.
    pub fn gpu_start(&self) -> GpuHandle {
        if self.shader_visible() {
            GpuHandle(self.cpu_start().0 as u64)
        } else {
            GpuHandle(0)
        }
    }

    /// Where descriptor `n` begins. Public so a test can prove the stride is the one slot 15 answered with.
    pub fn descriptor(&self, n: u32) -> usize {
        self.cpu_start().0 + n as usize * self.increment as usize
    }

    /// How many references the title holds.
    pub fn refs(&self) -> u32 {
        self.header.refs()
    }
}

fn answers(iid: &Iid) -> bool {
    *iid == com::IID_UNKNOWN
        || *iid == crate::fence::IID_OBJECT
        || *iid == crate::fence::IID_PAGEABLE
        || *iid == crate::fence::IID_DEVICE_CHILD
        || *iid == IID_HEAP
}

/// All eleven slots of `ID3D12DescriptorHeap`, in the header's order: object methods, then `GetDevice`,
/// `GetDesc`, and the two handle accessors.
pub static TABLE: Table<11> = Table([
    query_interface as *const (),
    com::add_ref as *const (),
    com::release_boxed::<Heap> as *const (),
    get_private_data as *const (),
    set_private_data as *const (),
    set_private_data_interface as *const (),
    set_name as *const (),
    get_device as *const (),
    get_desc as *const (),
    cpu_handle as *const (),
    gpu_handle as *const (),
]);

/// Slot 0.
///
/// # Safety
///
/// `this` must be a [`Heap`] this layer created; `iid` and `out` live or null.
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

/// Slot 7, `GetDevice`, delegated as the fence and queue delegate theirs.
///
/// # Safety
///
/// `this` must be a [`Heap`] this layer created.
pub unsafe extern "system" fn get_device(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract.
    let device = unsafe { &*(this as *const Heap) }.device;
    if device.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: a device header, which is what slot 14 was called with.
    unsafe { crate::query_interface(device, iid, out) }
}

/// Slot 8, `GetDesc`. Returns nothing — the interface says so, and a caller that expects no result must not
/// find a value where a garbage one would do.
///
/// # Safety
///
/// `this` must be a [`Heap`] this layer created; `desc` must be a live pointer to sixteen bytes (or null).
pub unsafe extern "system" fn get_desc(this: *const Header, desc: *mut HeapDesc) {
    if desc.is_null() {
        return;
    }
    // SAFETY: the caller's contract for both pointers.
    unsafe { *desc = (&*(this as *const Heap)).desc };
}

/// Slot 9, `GetCPUDescriptorHandleForHeapStart`, returned by value as the module doc explains.
///
/// # Safety
///
/// `this` must be a [`Heap`] this layer created.
pub unsafe extern "system" fn cpu_handle(this: *const Header) -> CpuHandle {
    // SAFETY: the caller's contract.
    unsafe { &*(this as *const Heap) }.cpu_start()
}

/// Slot 10, `GetGPUDescriptorHandleForHeapStart`.
///
/// # Safety
///
/// `this` must be a [`Heap`] this layer created.
pub unsafe extern "system" fn gpu_handle(this: *const Header) -> GpuHandle {
    // SAFETY: the caller's contract.
    unsafe { &*(this as *const Heap) }.gpu_start()
}

/// Device slot 14, `CreateDescriptorHeap(pDesc, riid, ppHeap)`.
///
/// # Safety
///
/// `out` must be a live pointer to a pointer (or null); `iid` live or null; `desc` a live descriptor; `this`,
/// when present, this layer's device.
pub unsafe extern "system" fn create_descriptor_heap(
    this: *const Header,
    desc: *const HeapDesc,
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
    if desc.is_null() {
        return com::E_INVALIDARG;
    }
    // SAFETY: checked non-null above; the type fixes the size.
    let desc = unsafe { *desc };
    // The stride is slot 15's answer, so a heap can only be built for a kind the device already sized. An
    // unknown kind answers zero there, and zero descriptors wide is not a heap.
    let increment = descriptor_increment(core::ptr::null(), desc.kind);
    if increment == 0 || desc.num_descriptors == 0 {
        return com::E_INVALIDARG;
    }
    let Some(bytes) =
        usize::try_from(desc.num_descriptors).ok().and_then(|n| n.checked_mul(increment as usize))
    else {
        return com::E_INVALIDARG;
    };
    if bytes > MAX_HEAP_BYTES {
        return com::E_OUTOFMEMORY;
    }
    let heap = Box::new(Heap {
        header: Header::new(&TABLE, 0),
        device: this,
        desc,
        increment,
        // Zeroed, because a descriptor the title never wrote should read as nothing rather than as whatever
        // the allocator left behind, which on a reused page could be a valid-looking descriptor for a
        // resource that no longer exists.
        memory: vec![0u8; bytes],
    });
    // The vector's buffer, not the box: the box moves into the raw pointer below and the buffer does not, and
    // the buffer is what a handle points into.
    let base = heap.memory.as_ptr() as usize;
    let span = Span { base, len: heap.memory.len(), kind: desc.kind, increment };
    let obj = Box::into_raw(heap);
    register(span);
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

    struct HeapRef(*mut Heap);
    impl HeapRef {
        fn header(&self) -> *const Header {
            self.0 as *const Header
        }
        fn heap(&self) -> &Heap {
            unsafe { &*self.0 }
        }
    }
    impl Drop for HeapRef {
        fn drop(&mut self) {
            unsafe { com::release_boxed::<Heap>(self.0) };
        }
    }

    /// Ask for a heap and report only the code, releasing anything that was built. This also exercises the
    /// release path on every refusal test, so a bad create cannot hide behind an unused pointer.
    fn attempt(kind: u32, num: u32, flags: u32) -> HResult {
        let desc = HeapDesc { kind, num_descriptors: num, flags, node_mask: 1 };
        let mut out: *mut c_void = core::ptr::null_mut();
        let hr = unsafe { create_descriptor_heap(device(), &desc, &IID_HEAP, &mut out) };
        if !out.is_null() {
            // SAFETY: the object create just handed us, and nothing else holds it.
            unsafe { com::release_boxed::<Heap>(out as *mut Heap) };
        }
        hr
    }

    fn make(kind: u32, num: u32, flags: u32) -> Result<HeapRef, HResult> {
        let desc = HeapDesc { kind, num_descriptors: num, flags, node_mask: 1 };
        let mut out: *mut c_void = core::ptr::null_mut();
        let hr = unsafe { create_descriptor_heap(device(), &desc, &IID_HEAP, &mut out) };
        if hr != com::S_OK {
            return Err(hr);
        }
        Ok(HeapRef(out as *mut Heap))
    }

    #[test]
    fn a_heap_is_as_wide_as_slot_fifteen_said_it_would_be() {
        // The two answers have to agree or the title's arithmetic lands between descriptors.
        for kind in 0..4u32 {
            let heap = make(kind, 8, 0).expect("a known kind must be accepted");
            let stride = descriptor_increment(core::ptr::null(), kind);
            assert_eq!(heap.heap().increment(), stride);
            assert_eq!(heap.heap().bytes(), 8 * stride as usize, "kind {kind}");
            assert_eq!(
                heap.heap().descriptor(3) - heap.heap().descriptor(1),
                2 * stride as usize,
                "descriptor three is exactly two strides from one"
            );
        }
    }

    #[test]
    fn the_cpu_handle_is_the_address_of_real_writable_memory() {
        let heap = make(0, 4, 0).expect("created");
        let base = unsafe { cpu_handle(heap.header()) };
        assert_ne!(base.0, 0);
        // Write the way the title does — handle plus index times stride — and read it back. Four bytes at the
        // last descriptor's start is the furthest legal write, and it must not leave the heap.
        let last = heap.heap().descriptor(3);
        // The last descriptor's *slot* ends the allocation — not a four-byte write into it, which is what this
        // assertion first claimed and why it failed against correct code: a stride of 32 leaves 28 bytes of
        // the slot empty.
        assert_eq!(last + heap.heap().increment() as usize, base.0 + heap.heap().bytes());
        // SAFETY: inside the allocation the heap owns.
        unsafe { core::ptr::write_unaligned(last as *mut u32, 0xdead_beef) };
        assert_eq!(unsafe { core::ptr::read_unaligned(last as *const u32) }, 0xdead_beef);
    }

    #[test]
    fn descriptors_start_empty_so_an_unwritten_one_reads_as_nothing() {
        let heap = make(2, 4, 0).expect("created");
        let base = heap.heap().cpu_start().0;
        // SAFETY: inside the allocation.
        let all_zero =
            unsafe { (0..heap.heap().bytes()).all(|i| core::ptr::read((base + i) as *const u8) == 0u8) };
        assert!(all_zero, "a descriptor the title never wrote must not look like somebody else's");
    }

    #[test]
    fn a_shader_visible_heap_reports_the_address_the_card_will_read() {
        let visible = make(2, 4, FLAG_SHADER_VISIBLE).expect("created");
        assert_eq!(
            unsafe { gpu_handle(visible.header()) }.0 as usize,
            visible.heap().cpu_start().0,
            "one address space: the GPU handle is the CPU address"
        );
        let hidden = make(2, 4, 0).expect("created");
        assert_eq!(unsafe { gpu_handle(hidden.header()) }.0, 0, "and a heap the card cannot read has no GPU handle");
    }

    #[test]
    fn the_descriptor_comes_back_as_the_title_wrote_it() {
        let want = HeapDesc { kind: 1, num_descriptors: 16, flags: FLAG_SHADER_VISIBLE, node_mask: 1 };
        let heap = make(1, 16, FLAG_SHADER_VISIBLE).expect("created");
        let mut got = HeapDesc::default();
        unsafe { get_desc(heap.header(), &mut got) };
        assert_eq!(got, want);
        assert_eq!(heap.heap().refs(), 1);
    }

    #[test]
    fn two_heaps_do_not_share_a_byte() {
        let a = make(0, 4, 0).expect("first");
        let b = make(0, 4, 0).expect("second");
        let (a0, a1) = (a.heap().cpu_start().0, a.heap().bytes());
        let (b0, b1) = (b.heap().cpu_start().0, b.heap().bytes());
        assert!(b0 >= a0 + a1 || a0 >= b0 + b1, "ranges {a0:x}..{:x} and {b0:x}..{:x} overlap", a0 + a1, b0 + b1);
    }

    #[test]
    fn a_kind_the_device_never_sized_is_refused_not_guessed() {
        assert_eq!(attempt(4, 8, 0), com::E_INVALIDARG, "kind four has no stride, so no heap");
        assert_eq!(attempt(0, 0, 0), com::E_INVALIDARG, "zero descriptors is not a heap");
        let mut out: *mut c_void = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            unsafe { create_descriptor_heap(device(), core::ptr::null(), &IID_HEAP, &mut out) },
            com::E_INVALIDARG,
            "and no descriptor at all is the title's error to hear about"
        );
        assert!(out.is_null());
    }

    #[test]
    fn an_absurd_request_is_refused_before_the_allocator_is_asked() {
        // Refusing here is a decision: the alternative is the allocator's failure, which arrives as nothing
        // in the log and a machine swapping.
        assert_eq!(attempt(2, u32::MAX, 0), com::E_OUTOFMEMORY, "the count is absurd, not the type");
        assert_eq!(attempt(2, 1 << 27, 0), com::E_OUTOFMEMORY, "16 GiB of descriptors is over the ceiling");
        assert_eq!(attempt(0, 1, 0), com::S_OK, "and one ordinary descriptor is fine");
    }

    #[test]
    fn the_table_is_the_eleven_slot_interface_it_claims_to_be() {
        assert_eq!(TABLE.0.len(), 11);
        assert!(std::ptr::eq(TABLE.slot(2), com::release_boxed::<Heap> as *const ()));
        assert!(std::ptr::eq(TABLE.slot(7), get_device as *const ()));
        assert!(std::ptr::eq(TABLE.slot(8), get_desc as *const ()));
        assert!(std::ptr::eq(TABLE.slot(9), cpu_handle as *const ()));
        assert!(std::ptr::eq(TABLE.slot(10), gpu_handle as *const ()));
    }
}
