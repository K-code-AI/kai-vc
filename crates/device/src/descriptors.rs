//! Descriptors: what the title asked to be visible, kept where the submission path can find it.
//!
//! # Why a table rather than the heap's own bytes
//!
//! In D3D12 the title never writes a descriptor. It calls `CreateShaderResourceView` with a description and a
//! handle, and *the runtime* encodes the bytes at that handle in a format only the driver understands. So in a
//! layer, the handle is not a payload — it is a key. What a submission path needs is the description the title
//! gave, and the only honest place for it is a table keyed by that handle, which is what this module is.
//!
//! We do **not** encode RDNA 2 or NVK descriptor words here. The card does not read these bytes; it gets
//! Vulkan descriptor sets built from these records, and inventing an encoding before the emitter exists would be
//! writing a format nobody can check. Where such an encoding would go is noted at [`copy_descriptors_simple`],
//! because a copy is the one operation whose meaning lives in the bytes rather than in the record.
//!
//! # Every handle is checked against a heap we made
//!
//! [`heap::locate`] answers whether an address is inside a live descriptor heap and what kind it is. A handle
//! that is not, or that lands mid-descriptor, or that points into a heap of the wrong type, is refused and
//! counted — not written, not guessed at. This is the same rule the memory pool follows: a title asking for
//! something that does not exist is a bug we want to see, and a record table that accepted arbitrary addresses
//! would grow forever on a title with a stray pointer, which is the starvation shape that stops this game.
//!
//! # The descriptions are kept as words, and the sizes are not PC's
//!
//! The descriptions are stored as the words the title passed, for two reasons: the emitter can decode them once
//! we know which view dimensions this title actually uses, and a field we misread in a log line is a wrong
//! number, while a field we misread in a struct we index is a wrong binding. The word counts are the ones a
//! working implementation of this title reads, and they differ from PC's headers:
//!
//! | call | words | PC |
//! |---|---|---|
//! | `CreateConstantBufferView` | 4 | 4 — address, then size |
//! | `CreateShaderResourceView`, `CreateUnorderedAccessView` | 10 | 10 |
//! | `CreateRenderTargetView`, `CreateDepthStencilView` | **6** | 8 |
//! | `CreateSampler` | 13 | 10 |
//!
//! Reading more than the caller passed is not a harmless over-read: a description that ends near a page boundary
//! faults, and it would fault inside the title's own call. So the counts are per call, and the console's
//! `CreateSamplerX` at slot 61 — whose description is 27 words, with tuning fields the PC struct has no room for
//! — is a different call and is *not* served here.
//!
//! # `CopyDescriptors` is not what the PC header says
//!
//! PC passes two arrays of `D3D12_DESCRIPTOR_RANGE` structs. The console's method takes **two arrays of start
//! addresses and two arrays of counts**, seven arguments in all, and a null counts array means one descriptor per
//! range. Getting this wrong would read the titles of one structure as the addresses of another and produce
//! handles from garbage — so the shape comes from a working implementation, and the test below pins the
//! null-counts rule that only the console version has.

use crate::heap;
use kaicom::Header;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// The widest description any call served here hands us: `CreateSampler` at thirteen words.
pub const MAX_WORDS: usize = 13;

/// What kind of descriptor a handle holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A buffer address and a size, the only kind with no resource object behind it.
    ConstantBuffer,
    ShaderResource,
    UnorderedAccess,
    RenderTarget,
    DepthStencil,
    Sampler,
}

impl Kind {
    /// The heap type this kind belongs in: 0 constant buffer, 1 sampler, 2 shader resource and unordered
    /// access, 3 render target and depth stencil.
    fn heap_kind(self) -> u32 {
        match self {
            Kind::ConstantBuffer => 0,
            Kind::Sampler => 1,
            Kind::ShaderResource | Kind::UnorderedAccess => 2,
            Kind::RenderTarget | Kind::DepthStencil => 3,
        }
    }

    /// The call that makes one, which is what the log says when it refuses one.
    fn call(self) -> &'static str {
        match self {
            Kind::ConstantBuffer => "CreateConstantBufferView",
            Kind::ShaderResource => "CreateShaderResourceView",
            Kind::UnorderedAccess => "CreateUnorderedAccessView",
            Kind::RenderTarget => "CreateRenderTargetView",
            Kind::DepthStencil => "CreateDepthStencilView",
            Kind::Sampler => "CreateSampler",
        }
    }
}

/// One descriptor, as the title described it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub kind: Kind,
    /// The resource object's address, or 0 for a constant buffer and a sampler.
    pub resource: usize,
    /// The counter resource of an unordered access view, 0 when the title passed none.
    pub counter: usize,
    /// The description, as passed. Unused words are zero, and [`Self::read`] says how many were there.
    pub words: [u32; MAX_WORDS],
    pub read: u8,
}

impl Record {
    /// A constant buffer's address and size. The address is the title's own — a graphics address is a CPU
    /// address in this layer, which is what `D3D12ConfigureVirtualMemoryX` told it — so this is the one
    /// descriptor kind that can be resolved completely without a resource object.
    pub fn buffer(&self) -> Option<(u64, u32)> {
        (self.kind == Kind::ConstantBuffer && self.read == 4).then(|| {
            (
                u64::from(self.words[0]) | u64::from(self.words[1]) << 32,
                self.words[2],
            )
        })
    }

    /// Format and view dimension, the two words the PC layout puts first in every view description. Read for
    /// the log and for grouping; a console difference in that order would show up as a nonsense format number
    /// in a printed line, which is the survivable place to discover it.
    pub fn format(&self) -> u32 {
        self.words[0]
    }

    pub fn dimension(&self) -> u32 {
        self.words[1]
    }
}

fn table() -> &'static Mutex<BTreeMap<u64, Record>> {
    static TABLE: OnceLock<Mutex<BTreeMap<u64, Record>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// What a handle holds, which is how the submission path reads the title's bindings.
pub fn at(handle: u64) -> Option<Record> {
    table().lock().unwrap_or_else(|p| p.into_inner()).get(&handle).copied()
}

/// How many descriptors are recorded. A title that never stops making them is a title we are not releasing,
/// and this is the number that says so.
pub fn tracked() -> usize {
    table().lock().unwrap_or_else(|p| p.into_inner()).len()
}

/// Drop the records a heap held, called when the heap goes away. Without this the table outlives the memory
/// its keys pointed into, and a later heap reusing those addresses would inherit bindings nobody asked for.
pub fn withdraw(base: usize, len: usize) {
    let mut table = table().lock().unwrap_or_else(|p| p.into_inner());
    table.retain(|handle, _| {
        // Wrapping, so a handle from some other heap lands on the far side of the range rather than panicking
        // the process on a subtraction overflow.
        (*handle as usize).wrapping_sub(base) >= len
    });
}

/// The refusals, as counts, because a title doing this once is a curiosity and doing it 40,000 times is the
/// story.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Refusals {
    /// A handle outside every descriptor heap this device made.
    pub outside: u64,
    /// A handle inside a heap, but not at the start of a descriptor in it.
    pub misaligned: u64,
    /// A handle in a heap of a kind the call does not write.
    pub wrong_kind: u64,
    /// A description the call requires and the title did not pass.
    pub undescribed: u64,
    /// A copy whose source we never wrote, so there is nothing to duplicate.
    pub untracked: u64,
}

static REFUSALS: [AtomicU64; 5] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

fn refuse(which: usize, args: impl FnOnce() -> String) {
    let n = REFUSALS[which].fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 {
        println!("device: {}", args());
    }
}

/// The refusals so far, in order.
pub fn refusals() -> Refusals {
    Refusals {
        outside: REFUSALS[0].load(Ordering::Relaxed),
        misaligned: REFUSALS[1].load(Ordering::Relaxed),
        wrong_kind: REFUSALS[2].load(Ordering::Relaxed),
        undescribed: REFUSALS[3].load(Ordering::Relaxed),
        untracked: REFUSALS[4].load(Ordering::Relaxed),
    }
}

/// The first few descriptors are printed, then counted silently.
///
/// This is the cheapest answer to a question the whole rendering path depends on and nobody has yet: which
/// view kinds, formats and dimensions does this title actually ask for. It decides what the emitter has to
/// support first, and it can only be answered by a run.
static SPOKEN: AtomicU64 = AtomicU64::new(0);
const SPOKEN_CAP: u64 = 8;

/// Words from a description, zeros where there is none.
///
/// # Safety
///
/// `src` is null or has room for `n` words, which is the calling convention of whichever `Create*` was asked
/// for; `n` never exceeds [`MAX_WORDS`].
unsafe fn words(src: *const u32, n: usize) -> ([u32; MAX_WORDS], u8) {
    let mut out = [0u32; MAX_WORDS];
    if src.is_null() || n == 0 {
        return (out, 0);
    }
    // SAFETY: the caller's contract, and `n` is bounded by the parameter's own call site.
    for (slot, i) in out.iter_mut().zip(0..n) {
        *slot = unsafe { *src.add(i) };
    }
    (out, n as u8)
}

/// Record one descriptor, after checking the handle is a real slot in a heap of the right kind.
///
/// # Safety
///
/// `desc` is null or has room for `n` words; `handle` is whatever the title was holding out. Nothing here
/// trusts `handle` until [`heap::locate`] has agreed to it.
unsafe fn place(kind: Kind, resource: usize, counter: usize, desc: *const u32, n: usize, handle: u64) {
    let Some(span) = heap::locate(handle) else {
        refuse(0, || {
            format!(
                "{} was handed handle {handle:#x}, which is not inside a descriptor heap this device made",
                kind.call()
            )
        });
        return;
    };
    let offset = handle as usize - span.base;
    if span.increment != 0 && !offset.is_multiple_of(usize::try_from(span.increment).unwrap_or(1)) {
        refuse(1, || {
            format!(
                "{} was handed handle {handle:#x}, which is {offset} bytes into a descriptor of {} in that heap",
                kind.call(),
                span.increment
            )
        });
        return;
    }
    if span.kind != kind.heap_kind() {
        refuse(2, || {
            format!(
                "{} wrote into a heap of type {}, which is not where a {:?} belongs",
                kind.call(),
                span.kind,
                kind
            )
        });
        return;
    }

    // A constant buffer and a sampler have no default: without a description there is no address to bind and
    // no filter to sample with. Recording zeros would be inventing a buffer at address zero, which in this
    // layer is a real address the card could be pointed at.
    if matches!(kind, Kind::ConstantBuffer | Kind::Sampler) && desc.is_null() {
        refuse(3, || {
            format!("{} was called with no description, which has no meaning here", kind.call())
        });
        return;
    }

    let (words, read) = unsafe { words(desc, n) };
    let record = Record { kind, resource, counter, words, read };
    table().lock().unwrap_or_else(|p| p.into_inner()).insert(handle, record);

    let spoken = SPOKEN.fetch_add(1, Ordering::Relaxed);
    if spoken < SPOKEN_CAP {
        println!(
            "device: {} → handle {handle:#x} in heap {:#x} slot {} — format {} dimension {} resource {:#x}{}",
            kind.call(),
            span.base,
            offset / usize::try_from(span.increment).unwrap_or(1),
            record.format(),
            record.dimension(),
            resource,
            if counter != 0 { ", with a counter resource" } else { "" }
        );
    }
}

/// Device slot 17. `desc` is `(address, size)` and is the whole descriptor.
///
/// # Safety
///
/// `desc` is null or a `D3D12_CONSTANT_BUFFER_VIEW_DESC`; `handle` is a slot in a constant buffer heap.
pub unsafe extern "system" fn create_constant_buffer_view(
    _this: *const Header,
    desc: *const u32,
    handle: u64,
) {
    // SAFETY: the caller's contract for this method; `place` checks the handle before using anything.
    unsafe { place(Kind::ConstantBuffer, 0, 0, desc, 4, handle) };
}

/// Device slot 18. A null description means a default view of the resource, which is a legal and common call;
/// it is recorded with no words and the resource pointer, which is exactly what is known.
///
/// # Safety
///
/// `resource` is a resource this device made or null; `desc` is null or ten words; `handle` is a slot in a
/// shader-visible heap.
pub unsafe extern "system" fn create_shader_resource_view(
    _this: *const Header,
    resource: *const Header,
    desc: *const u32,
    handle: u64,
) {
    // SAFETY: as above.
    unsafe { place(Kind::ShaderResource, resource as usize, 0, desc, 10, handle) };
}

/// Device slot 19, which is the one call with two objects: the resource and its counter.
///
/// # Safety
///
/// As [`create_shader_resource_view`], with `counter` a resource or null.
pub unsafe extern "system" fn create_unordered_access_view(
    _this: *const Header,
    resource: *const Header,
    counter: *const Header,
    desc: *const u32,
    handle: u64,
) {
    // SAFETY: as above.
    unsafe {
        place(Kind::UnorderedAccess, resource as usize, counter as usize, desc, 10, handle)
    };
}

/// Device slot 20. Six words, not PC's eight.
///
/// # Safety
///
/// `resource` is a resource or null; `desc` is null or six words; `handle` is a slot in a render target heap.
pub unsafe extern "system" fn create_render_target_view(
    _this: *const Header,
    resource: *const Header,
    desc: *const u32,
    handle: u64,
) {
    // SAFETY: as above.
    unsafe { place(Kind::RenderTarget, resource as usize, 0, desc, 6, handle) };
}

/// Device slot 21, same shape as a render target view and kept distinct because a depth view binds differently.
///
/// # Safety
///
/// As [`create_render_target_view`].
pub unsafe extern "system" fn create_depth_stencil_view(
    _this: *const Header,
    resource: *const Header,
    desc: *const u32,
    handle: u64,
) {
    // SAFETY: as above.
    unsafe { place(Kind::DepthStencil, resource as usize, 0, desc, 6, handle) };
}

/// Device slot 22. Thirteen words — three more than the PC sampler description, which is why this count is not
/// shared with the views. Slot 61's `CreateSamplerX` takes 27 and is a different call.
///
/// # Safety
///
/// `desc` is thirteen words; `handle` is a slot in a sampler heap.
pub unsafe extern "system" fn create_sampler(
    _this: *const Header,
    desc: *const u32,
    handle: u64,
) {
    // SAFETY: as above.
    unsafe { place(Kind::Sampler, 0, 0, desc, 13, handle) };
}

/// `count` descriptors from `src` to `dst`, both at the stride the heap they live in publishes.
///
/// The records move; **the bytes do not**, and that is the deliberate difference from a real driver: the bytes
/// in our heap have no meaning yet, because we have not chosen an encoding, and a submission path reads the
/// record. When a hardware encoding exists — for a copy the card performs itself rather than one we translate —
/// this is the function that gains a byte copy alongside it.
///
/// # Safety
///
/// `dst` and `src` are slots in heaps of type `kind`; `count` is the title's, and the span it implies must fit.
pub unsafe extern "system" fn copy_descriptors_simple(
    _this: *const Header,
    count: u32,
    dst: u64,
    src: u64,
    kind: u32,
) {
    if count == 0 || dst == 0 || src == 0 {
        return;
    }
    let Some(span) = heap::locate(dst) else {
        refuse(0, || {
            format!(
                "CopyDescriptorsSimple of {count} descriptors of type {kind} was handed destination {dst:#x}, \
                 outside every descriptor heap this device made"
            )
        });
        return;
    };
    let step = u64::from(span.increment);
    if step == 0 {
        return;
    }
    let mut moved = 0u32;
    let mut missing = 0u32;
    {
        let mut table = table().lock().unwrap_or_else(|p| p.into_inner());
        for i in 0..count {
            let from = src.wrapping_add(u64::from(i) * step);
            match table.get(&from).copied() {
                Some(record) => {
                    table.insert(dst.wrapping_add(u64::from(i) * step), record);
                    moved += 1;
                }
                None => missing += 1,
            }
        }
    }
    if missing != 0 {
        refuse(4, || {
            format!(
                "CopyDescriptorsSimple was asked to copy {missing} descriptor(s) we never wrote, so they carry \
                 nothing; a descriptor created before this heap existed, or one the title wrote itself"
            )
        });
    }
    let _ = moved;
}

/// Device slot 23, the console's shape: start addresses and counts in separate arrays, a null counts array
/// meaning one descriptor per range, ranges paired in order.
///
/// # Safety
///
/// `dst_starts`/`src_starts` are arrays of `dst_ranges`/`src_ranges` addresses; the matching `*_sizes` arrays
/// are null or have that many entries.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "system" fn copy_descriptors(
    _this: *const Header,
    dst_ranges: u32,
    dst_starts: *const u64,
    dst_sizes: *const u32,
    src_ranges: u32,
    src_starts: *const u64,
    src_sizes: *const u32,
    kind: u32,
) {
    if dst_starts.is_null() || src_starts.is_null() || dst_ranges == 0 || src_ranges == 0 {
        return;
    }
    if dst_ranges != src_ranges {
        refuse(4, || {
            format!(
                "CopyDescriptors of type {kind} was given {dst_ranges} destination ranges and {src_ranges} \
                 source ranges; they pair in order, so the extra ones are dropped rather than guessed at"
            )
        });
    }
    let paired = usize::try_from(dst_ranges.min(src_ranges)).unwrap_or(usize::MAX);
    // SAFETY: both arrays are the caller's contract and `paired` is within both lengths.
    let pairs = unsafe {
        (0..paired).map(|i| {
            (
                *dst_starts.add(i),
                if dst_sizes.is_null() { 1 } else { *dst_sizes.add(i) },
                *src_starts.add(i),
                if src_sizes.is_null() { 1 } else { *src_sizes.add(i) },
            )
        })
    };
    for (dst, dst_count, src, src_count) in pairs {
        let n = dst_count.min(src_count);
        if n == 0 {
            continue;
        }
        if n != dst_count || n != src_count {
            refuse(4, || {
                format!(
                    "CopyDescriptors paired a range of {dst_count} destinations with a range of {src_count} \
                     sources; {n} descriptors move and the rest are dropped"
                )
            });
        }
        // SAFETY: the caller's contract, and each pair is a run of slots in a heap of this type.
        unsafe { copy_descriptors_simple(std::ptr::null(), n, dst, src, kind) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heap::{self, HeapDesc};
    use kaicom as com;

    /// A real heap, made through the device's own entry point, addressed the way the title addresses it: the
    /// base comes out of the object's vtable and the stride comes out of slot 15, so neither is assumed.
    struct Heap {
        object: *mut heap::Heap,
        base: u64,
        step: u64,
    }

    impl Heap {
        fn new(kind: u32, count: u32) -> Self {
            let mut out: *mut core::ffi::c_void = core::ptr::null_mut();
            let desc = HeapDesc { kind, num_descriptors: count, flags: 0, node_mask: 0 };
            // SAFETY: `out` is ours, the description is a live local, and the identifier is the descriptor
            // heap interface's own.
            let hr = unsafe { heap::create_descriptor_heap(std::ptr::null(), &desc, &heap::IID_HEAP, &mut out) };
            assert_eq!(hr, com::S_OK, "the heap comes from the same call the title uses");
            let object = out.cast::<heap::Heap>();
            // SAFETY: the object is live, and `cpu_handle` is slot 7 of its table.
            let base = unsafe { heap::cpu_handle(object as *const kaicom::Header) };
            Self {
                object,
                base: base.0 as u64,
                step: u64::from(crate::descriptor_increment(std::ptr::null(), kind)),
            }
        }

        fn slot(&self, index: u32) -> u64 {
            self.base + u64::from(index) * self.step
        }
    }

    impl Drop for Heap {
        fn drop(&mut self) {
            // SAFETY: one release for the one reference the create call handed out, through the same
            // `release_boxed` the object's table names in slot 2, which is what frees it. A plain `release`
            // would only decrement and leak the heap, leaving its span registered.
            unsafe { com::release_boxed(self.object) };
        }
    }

    fn cbv_desc(address: u64, size: u32) -> [u32; 4] {
        [address as u32, (address >> 32) as u32, size, 0]
    }

    #[test]
    fn a_constant_buffer_view_is_the_address_and_the_size_the_title_gave() {
        let heap = Heap::new(0, 4);
        let at = heap.slot(2);
        let desc = cbv_desc(0x1_0000_0000, 4096);
        // SAFETY: `desc` is live and four words; the handle is a slot in a heap we just made.
        unsafe { create_constant_buffer_view(std::ptr::null(), desc.as_ptr(), at) };
        let record = at_record(at).expect("recorded");
        assert_eq!(record.kind, Kind::ConstantBuffer);
        assert_eq!(record.buffer(), Some((0x1_0000_0000, 4096)));
        assert_eq!(record.read, 4);
    }

    fn at_record(handle: u64) -> Option<Record> {
        super::at(handle)
    }

    #[test]
    fn a_view_without_a_description_is_recorded_as_a_default_view_and_not_as_nothing() {
        let heap = Heap::new(2, 4);
        let at = heap.slot(1);
        let resource = 0xdead_beef;
        // SAFETY: a null description is legal here, and the handle is ours.
        unsafe {
            create_shader_resource_view(std::ptr::null(), resource as *const kaicom::Header, std::ptr::null(), at)
        };
        let record = at_record(at).expect("the default view is still a binding");
        assert_eq!((record.kind, record.resource, record.read), (Kind::ShaderResource, resource, 0));
    }

    #[test]
    fn a_counter_resource_survives_the_call_because_a_uav_needs_both() {
        let heap = Heap::new(2, 4);
        let at = heap.slot(0);
        // SAFETY: our handle; descriptions null.
        unsafe {
            create_unordered_access_view(
                std::ptr::null(),
                0x1111 as *const kaicom::Header,
                0x2222 as *const kaicom::Header,
                std::ptr::null(),
                at,
            )
        };
        let record = at_record(at).expect("recorded");
        assert_eq!((record.resource, record.counter), (0x1111, 0x2222));
    }

    #[test]
    fn a_handle_outside_every_heap_is_refused_rather_than_recorded() {
        let before = refusals().outside;
        let desc = cbv_desc(0x8000, 16);
        // SAFETY: a plausible-looking address that is nobody's descriptor slot.
        unsafe { create_constant_buffer_view(std::ptr::null(), desc.as_ptr(), 0x7fff_ffff_0000) };
        assert!(at_record(0x7fff_ffff_0000).is_none(), "nothing is written where the title asked");
        assert!(refusals().outside > before, "and the refusal is counted");
    }

    /// The refusal assertions say `> before` rather than `== before + 1`, on purpose: the counters are
    /// process-wide, the suite runs tests in parallel, and an exact equality here is the flake that already bit
    /// `placements` — a test that passed for days on an idle machine and failed on a loaded one because another
    /// thread's traffic moved a global count. What is asserted exactly is the thing that must be exact: that
    /// nothing was recorded.
    #[test]
    fn a_handle_in_the_middle_of_a_descriptor_is_its_own_refusal() {
        let heap = Heap::new(0, 4);
        let before = refusals().misaligned;
        let desc = cbv_desc(0x8000, 16);
        // SAFETY: one byte past a real slot, which no caller can mean.
        unsafe { create_constant_buffer_view(std::ptr::null(), desc.as_ptr(), heap.slot(1) + 1) };
        assert!(refusals().misaligned > before, "counted at least once more");
    }

    #[test]
    fn a_view_written_into_the_wrong_kind_of_heap_is_refused() {
        // A render target view into a constant buffer heap: the addresses are all valid, which is what makes
        // this worth catching — the title would go on binding a slot that never becomes a render target.
        let heap = Heap::new(0, 4);
        let before = refusals().wrong_kind;
        // SAFETY: our handle; null description, which is legal for a render target view.
        unsafe { create_render_target_view(std::ptr::null(), std::ptr::null(), std::ptr::null(), heap.slot(1)) };
        assert!(refusals().wrong_kind > before, "counted at least once more");
        assert!(at_record(heap.slot(1)).is_none());
    }

    #[test]
    fn a_constant_buffer_view_with_no_description_refuses_because_zero_is_a_real_address_here() {
        let heap = Heap::new(0, 4);
        let before = refusals().undescribed;
        // SAFETY: our handle; the null description is the point.
        unsafe { create_constant_buffer_view(std::ptr::null(), std::ptr::null(), heap.slot(0)) };
        assert!(refusals().undescribed > before, "counted at least once more");
        assert!(at_record(heap.slot(0)).is_none(), "recording it would bind the card to address zero");
    }

    #[test]
    fn a_simple_copy_moves_the_binding() {
        let heap = Heap::new(2, 8);
        let (from, to) = (heap.slot(0), heap.slot(3));
        let desc = [71u32, 4, 0, 0, 0, 0, 0, 0, 0, 0];
        // SAFETY: our handles; ten words of description, which is what this call reads.
        unsafe {
            create_shader_resource_view(std::ptr::null(), 0x9999 as *const kaicom::Header, desc.as_ptr(), from)
        };
        // SAFETY: both handles are slots in the same heap, four descriptors apart.
        unsafe { copy_descriptors_simple(std::ptr::null(), 1, to, from, 2) };
        let moved = at_record(to).expect("the destination holds it now");
        assert_eq!((moved.kind, moved.resource, moved.format()), (Kind::ShaderResource, 0x9999, 71));
    }

    #[test]
    fn a_copy_of_several_moves_each_one_at_the_heaps_own_stride() {
        let heap = Heap::new(2, 8);
        for i in 0..3u32 {
            // SAFETY: our slots, in a heap we made.
            unsafe {
                create_shader_resource_view(
                    std::ptr::null(),
                    (0x10 + i) as *const kaicom::Header,
                    std::ptr::null(),
                    heap.slot(i),
                )
            };
        }
        // SAFETY: three descriptors from slot 0 to slot 4, non-overlapping.
        unsafe { copy_descriptors_simple(std::ptr::null(), 3, heap.slot(4), heap.slot(0), 2) };
        for i in 0..3u32 {
            let record = at_record(heap.slot(4 + i)).unwrap_or_else(|| panic!("slot {} was not filled", 4 + i));
            assert_eq!(record.resource, 0x10 + usize::try_from(i).unwrap());
        }
        assert!(at_record(heap.slot(7)).is_none(), "and nothing beyond the count moves");
    }

    #[test]
    fn copying_something_we_never_wrote_is_said_rather_than_invented() {
        let heap = Heap::new(2, 8);
        let before = refusals().untracked;
        // SAFETY: both slots are real; the source was never described.
        unsafe { copy_descriptors_simple(std::ptr::null(), 2, heap.slot(2), heap.slot(0), 2) };
        assert!(refusals().untracked > before, "counted at least once more");
        assert!(at_record(heap.slot(2)).is_none(), "an empty source stays empty rather than becoming a binding");
    }

    #[test]
    fn a_null_counts_array_means_one_descriptor_per_range() {
        // The console's shape, which the PC header does not have: ranges are parallel arrays of addresses and
        // counts, and no counts array means one each.
        let heap = Heap::new(2, 8);
        for i in 0..2u32 {
            // SAFETY: our slots.
            unsafe {
                create_shader_resource_view(
                    std::ptr::null(),
                    (0xa0 + i) as *const kaicom::Header,
                    std::ptr::null(),
                    heap.slot(i),
                )
            };
        }
        let dst = [heap.slot(4), heap.slot(5)];
        let src = [heap.slot(0), heap.slot(1)];
        // SAFETY: two ranges each way, counts omitted, which means one descriptor per range.
        unsafe {
            copy_descriptors(
                std::ptr::null(),
                2,
                dst.as_ptr(),
                std::ptr::null(),
                2,
                src.as_ptr(),
                std::ptr::null(),
                2,
            )
        };
        assert_eq!(at_record(heap.slot(4)).map(|r| r.resource), Some(0xa0));
        assert_eq!(at_record(heap.slot(5)).map(|r| r.resource), Some(0xa1));
    }

    #[test]
    fn a_counts_array_moves_the_number_of_descriptors_it_names() {
        let heap = Heap::new(2, 16);
        for i in 0..5u32 {
            // SAFETY: our slots.
            unsafe {
                create_shader_resource_view(
                    std::ptr::null(),
                    (0xb0 + i) as *const kaicom::Header,
                    std::ptr::null(),
                    heap.slot(i),
                )
            };
        }
        let dst = [heap.slot(8)];
        let src = [heap.slot(0)];
        let (dst_n, src_n) = ([3u32], [5u32]);
        // SAFETY: one range each way; the shorter count wins, which the refusal below says out loud.
        unsafe {
            copy_descriptors(
                std::ptr::null(),
                1,
                dst.as_ptr(),
                dst_n.as_ptr(),
                1,
                src.as_ptr(),
                src_n.as_ptr(),
                2,
            )
        };
        assert_eq!(at_record(heap.slot(8)).map(|r| r.resource), Some(0xb0));
        assert_eq!(at_record(heap.slot(10)).map(|r| r.resource), Some(0xb2));
        assert_eq!(at_record(heap.slot(11)), None, "the range of three does not take a fourth");
    }

    #[test]
    fn a_sampler_is_recorded_in_the_heap_that_holds_samplers() {
        let heap = Heap::new(1, 4);
        let at = heap.slot(1);
        let desc = [3u32, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        // SAFETY: thirteen words, which is this call's own description size.
        unsafe { create_sampler(std::ptr::null(), desc.as_ptr(), at) };
        let record = at_record(at).expect("recorded");
        assert_eq!((record.kind, record.read), (Kind::Sampler, 13));
        assert_eq!(record.words[0], 3, "the filter word is kept as passed");
    }

    #[test]
    fn a_heap_being_gone_takes_its_descriptors_with_it() {
        let heap = Heap::new(2, 4);
        let at = heap.slot(0);
        // SAFETY: our slot.
        unsafe {
            create_shader_resource_view(std::ptr::null(), 0x5555 as *const kaicom::Header, std::ptr::null(), at)
        };
        assert!(at_record(at).is_some());
        drop(heap);
        assert_eq!(at_record(at), None, "the table cannot outlive the memory its keys pointed into");
    }
}
