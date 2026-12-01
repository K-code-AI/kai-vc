//! A resource the title placed at an address it chose — the UMA design's reason for existing.
//!
//! Device slot 133 (`0x428`), the console's `CreatePlacedResourceX1`:
//! `CreatePlacedResourceX1(address, desc, layout, clear_value, riid, out)`. The title hands us an address inside
//! its own memory — which for us is inside the pool — and a description, and expects a resource object whose
//! `Map` gives it those bytes. No copy is involved, and that is the whole point: the 26.6 ms of buffer copies out
//! and 3.8 ms of texture uploads in the reference's frame are what this replaces.
//!
//! ## What `Map` is allowed to return, and what it refuses
//!
//! Handing back a pointer is only correct if those bytes mean what the caller thinks they mean:
//!
//! - A resource [`xg`] calls `InPlace` is rows in memory, which is what an imported host allocation is, so a
//!   subresource offset computed from the mip chain lands on the right row.
//! - A resource [`xg`] calls `Swizzled` or `Multisampled` is **not** rows. Returning the address there would give
//!   the CPU scrambled bytes that look like pixels — silent corruption, the one failure mode this layer must not
//!   have — so it is refused with a printed reason.
//! - Anything [`xg`] calls `NotATexture` is a shape it has not seen spelled, which is what a buffer is. There the
//!   only subresource accepted is 0, and the answer is the address the title itself gave: nothing invented, and
//!   correct for a buffer because a buffer's storage is its address.
//!
//! The dimension numbers are deliberately not hard-coded here. `docs/knowledge.md` records that the reference
//! layer uses `4` for `TEXTURE_2D` in one place and `3` in another, so a constant copied from either would be a
//! coin toss; `xg`'s `sampleability` is the thing that has actually been checked against the title's descriptions,
//! and every refusal prints the dimension number it was given. If the title maps something we refused, the log
//! says which shape, and that is the answer this round could not get from a header.
//!
//! `GetGPUVirtualAddress` answers 0 — "no GPU address" — because a GPU address is something an import gives us and
//! nothing has been imported yet. Returning the CPU address in its place would let a descriptor point the card at
//! an address nobody mapped, which is a GPU fault at best and silent memory damage at worst. The seam that
//! imports the pool replaces this; until then a title asking gets the honest zero and one line in the log.

use crate::{get_private_data, set_name, set_private_data, set_private_data_interface};
use kaicom::{self as com, Boxed, Header, HResult, Iid, Table};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

/// `IID_ID3D12Resource`, console value `696442be-a72e-4059-bc79-5b5c98040fad`.
///
/// Written down from the reference layer's `RESOURCE_IIDS[0]` — the value the implementation that runs this title
/// hands resources out under — and **not** from memory: the first draft of this file carried a plausible
/// `6964b42a-…` recalled from the PC interface, which no header on this machine contains, and which would have
/// answered the title's first `QueryInterface` on every resource with `E_NOINTERFACE`. The PC identifier is
/// deliberately not asserted here, because the value that matters is the one the title asks with.
pub const IID_RESOURCE: Iid =
    com::guid(0x6964_42be, 0xa72e, 0x4059, [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad]);

/// `D3D12_RANGE`, the byte span a `Map` says the CPU will touch. `SIZE_T` on both edges, so 16 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Range {
    pub begin: usize,
    pub end: usize,
}

const _: () = assert!(std::mem::size_of::<Range>() == 16);

/// A resource at the title's address.
#[repr(C)]
pub struct Resource {
    header: Header,
    device: *const Header,
    desc: xg::ResourceDesc,
    /// The address the title placed it at, which is inside the pool and is what `Map` returns.
    address: u64,
    /// The layout the title asked for, kept because it is part of what the title was promised.
    layout: u32,
    /// Bytes the resource occupies, when `xg` could compute them. `None` is recorded as zero with the shape
    /// refused at `Map` time rather than as a size nobody agreed to.
    footprint: usize,
    /// Times `Map` succeeded. A resource that is mapped every frame is a resource the CPU is touching, which is
    /// the fact the residency model needs and cannot otherwise see.
    maps: AtomicU64,
}

const _: () = assert!(std::mem::offset_of!(Resource, header) == 0);

/// Withdraw the placement when the title lets go of the last reference.
///
/// `release_boxed` is what reclaims the `Box`, so this runs exactly once per resource — the same moment the
/// object's memory goes, which is the moment its address stops being ours to describe to anything that asks.
impl Drop for Resource {
    fn drop(&mut self) {
        crate::placements::withdraw(self.address);
    }
}

// SAFETY: the assert above puts the header at offset zero, and `create_placed_resource_at_address` is the only
// place a `Resource` is made, so any pointer the title holds is a `Box` we reclaim on the last release.
unsafe impl Boxed for Resource {
    fn header(&mut self) -> &mut Header {
        &mut self.header
    }
}

impl Resource {
    pub fn header(&self) -> *const Header {
        &self.header
    }

    /// The address the title placed this at.
    pub fn address(&self) -> u64 {
        self.address
    }

    /// The description as we were given it.
    pub fn desc(&self) -> &xg::ResourceDesc {
        &self.desc
    }

    /// Bytes we agreed the resource occupies.
    pub fn footprint(&self) -> usize {
        self.footprint
    }

    /// Successful `Map` calls so far.
    pub fn maps(&self) -> u64 {
        self.maps.load(Ordering::Relaxed)
    }

    pub fn refs(&self) -> u32 {
        self.header.refs()
    }

    /// Where a subresource begins inside this resource, in bytes, or `None` when we cannot say.
    ///
    /// Subresources are numbered mip-fastest — `mip + slice * mip_levels` — which is the ordering the API
    /// specifies and the one the reference's own arithmetic uses.
    fn subresource(&self, sub: u32) -> Option<usize> {
        match xg::sampleability(&self.desc) {
            xg::Sampleability::InPlace => {
                let info = xg::format_info(self.desc.format)?;
                let mips = u32::from(self.desc.mips.max(1));
                let slices = usize::from(self.desc.depth_or_array.max(1));
                let mip = sub.checked_rem(mips)?;
                let slice = usize::try_from(sub / mips).ok()?;
                if slice >= slices {
                    return None;
                }
                let width = u32::try_from(self.desc.width).ok()?;
                let chain = xg::linear_chain(
                    info.bytes,
                    info.block,
                    info.block,
                    width,
                    self.desc.height.max(1),
                    mips,
                );
                let (at, _) = *chain.get(mip as usize)?;
                let slice_bytes =
                    xg::linear_chain_size(info.bytes, info.block, info.block, width, self.desc.height.max(1), mips);
                Some(at + slice.checked_mul(slice_bytes)?)
            }
            // A swizzle is not rows, and MSAA is not either: no offset into those is a byte range a CPU can use.
            xg::Sampleability::Swizzled(_) | xg::Sampleability::Multisampled => None,
            // Not a shape `xg` reads as a texture, which is what a buffer is. Whole resource only.
            xg::Sampleability::NotATexture => (sub == 0).then_some(0),
        }
    }
}

fn answers(iid: &Iid) -> bool {
    *iid == com::IID_UNKNOWN
        || *iid == crate::fence::IID_OBJECT
        || *iid == crate::fence::IID_PAGEABLE
        || *iid == crate::fence::IID_DEVICE_CHILD
        || *iid == IID_RESOURCE
}

/// The console's `ID3D12Resource`: IUnknown's three, `ID3D12Object`'s four, `GetDevice`, then the resource
/// methods — `Map` at 8, `Unmap` at 9, `GetDesc` at 10, `GetGPUVirtualAddress` at 11 — and a documented refusal
/// from 15 on.
///
/// Thirty-two slots because the console's interface is longer than the PC header's — the reference's comment
/// counts "resource 10 (7 as on PC, then 3 console ones)" and asserts at least 20 — and an unknown slot must
/// answer rather than let the title read past our array. See the note in [`crate::allocator`] for why one stub
/// is safe whatever signature it is given.
pub static TABLE: Table<32> = Table([
    query_interface as *const (),
    com::add_ref as *const (),
    com::release_boxed::<Resource> as *const (),
    get_private_data as *const (),
    set_private_data as *const (),
    set_private_data_interface as *const (),
    set_name as *const (),
    get_device as *const (),
    map as *const (),
    unmap as *const (),
    get_desc as *const (),
    gpu_address as *const (),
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
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
    refused as *const (),
]);

/// Said once per shape, so the log tells us whether the title maps something we cannot serve and with what
/// dimension number, instead of us guessing that number from a header.
fn refused_to_map(desc: &xg::ResourceDesc, sub: u32) {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<Vec<u64>>> = std::sync::OnceLock::new();
    let key = (desc.dimension as u64) << 32 | u64::from(sub);
    let seen = SEEN.get_or_init(Default::default);
    let fresh = {
        let mut guard = seen.lock().unwrap_or_else(|p| p.into_inner());
        if guard.contains(&key) {
            false
        } else {
            guard.push(key);
            true
        }
    };
    if fresh {
        println!(
            "resource: Map refused on a resource of dimension {} ({}x{}, {} mip(s), layout {:#x}); \
             the bytes there are not rows we can hand the CPU",
            desc.dimension, desc.width, desc.height, desc.mips, desc.layout
        );
    }
}

/// Slot 0.
///
/// # Safety
///
/// `this` must be a [`Resource`] this layer created; `iid` live or null; `out` room for a pointer or null.
pub unsafe extern "system" fn query_interface(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract.
    let Some(want) = (unsafe { iid.as_ref() }) else {
        return com::E_POINTER;
    };
    if !answers(want) {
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

/// Slot 7, `GetDevice`.
///
/// # Safety
///
/// `this` must be a [`Resource`] this layer created; `iid` and `out` as on any `QueryInterface`.
pub unsafe extern "system" fn get_device(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract.
    let device = unsafe { &*(this as *const Resource) }.device;
    if device.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: the caller's contract; `query_interface` takes the reference.
    unsafe { crate::query_interface(device, iid, out) }
}

/// Slot 8, `Map`: the CPU wants to read or write this resource's bytes.
///
/// The read range is a hint about which bytes the CPU will touch — coherence information for a driver that has
/// two copies. There is one copy here, the title's own memory, so the range cannot change what is correct and is
/// not read.
///
/// # Safety
///
/// `this` must be a [`Resource`] this layer created; `read` must be null or a [`Range`]; `data` must be room for
/// one pointer.
pub unsafe extern "system" fn map(
    this: *const Header,
    sub: u32,
    _read: *const Range,
    data: *mut *mut c_void,
) -> HResult {
    if data.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: checked non-null above.
    let slot = unsafe { &mut *data };
    *slot = core::ptr::null_mut();
    // SAFETY: the caller's contract.
    let resource = unsafe { &*(this as *const Resource) };
    let Some(at) = resource.subresource(sub) else {
        refused_to_map(&resource.desc, sub);
        return com::E_INVALIDARG;
    };
    *slot = (resource.address as usize + at) as *mut c_void;
    resource.maps.fetch_add(1, Ordering::Relaxed);
    com::S_OK
}

/// Slot 9, `Unmap`. Returns nothing, per the header. Nothing was copied, so there is nothing to flush.
///
/// # Safety
///
/// `this` must be a [`Resource`] this layer created. `written` is not read, for the reason `Map` gives.
pub unsafe extern "system" fn unmap(_this: *const Header, _sub: u32, _written: *const Range) {}

/// Slot 10, `GetDesc`, which the header returns **by value**: the description is 0x38 bytes, so on this ABI the
/// caller passes a hidden return pointer first and gets it back in `rax`. Written the way slot 25's answer is.
///
/// # Safety
///
/// `out` must be room for one [`xg::ResourceDesc`]; `this` must be a [`Resource`] this layer created.
pub unsafe extern "system" fn get_desc(
    out: *mut xg::ResourceDesc,
    this: *const Header,
) -> *mut xg::ResourceDesc {
    // SAFETY: the caller's contract, both for its slot and for ours.
    // SAFETY: both pointers are the caller's contract, checked there.
    unsafe { *out = (&*(this as *const Resource)).desc };
    out
}

/// Slot 11, `GetGPUVirtualAddress`: 0, meaning none, until something imports the pool and gives it one. See the
/// module note on why the CPU address is not returned in its place.
///
/// # Safety
///
/// `this` must be a [`Resource`] this layer created.
pub unsafe extern "system" fn gpu_address(this: *const Header) -> u64 {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        println!("resource: asked for a GPU address; none exists until the pool is imported, answering 0");
    }
    // SAFETY: the caller's contract, and only the reference count of a call is taken from it.
    let _ = unsafe { &*(this as *const Resource) };
    0
}

/// Slots 12 and 15 up: newer methods, answered rather than jumped into. Reads no arguments, so any real
/// signature is safe to call.
///
/// # Safety
///
/// `this` must be a header of some object we made; nothing else is read.
pub unsafe extern "system" fn refused(_this: *const Header) -> HResult {
    com::E_NOTIMPL
}

/// Device slot 133, `CreatePlacedResourceX1(address, desc, layout, clear_value, riid, out)`.
///
/// `clear_value` is accepted and ignored: clearing is work for whoever has a device copy of the bytes, and the
/// point of placing a resource in the pool is that there is no device copy to clear.
///
/// # Safety
///
/// `desc` must be a live description or null; `iid` live or null; `out` room for one pointer, or null.
pub unsafe extern "system" fn create_placed_resource_at_address(
    this: *const Header,
    address: u64,
    desc: *const xg::ResourceDesc,
    layout: u32,
    _clear: *const c_void,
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
    // SAFETY: the caller's contract.
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return com::E_INVALIDARG;
    };
    if address == 0 {
        // Placing at zero is not placement, it is a bug in whatever computed the address.
        return com::E_INVALIDARG;
    }
    let footprint = xg::linear_allocation(&desc).unwrap_or_default();
    // Recorded before the object is handed over, so an observer that reacts by looking the address up finds the
    // entry rather than racing the title's own first use of it.
    crate::placements::record(crate::placements::Placement {
        address,
        footprint,
        dimension: desc.dimension,
        format: desc.format,
        width: desc.width,
        height: desc.height,
        mips: desc.mips,
        layout,
    });
    let resource = Box::new(Resource {
        header: Header::new(&TABLE, 0),
        device: this,
        desc,
        address,
        layout,
        footprint,
        maps: AtomicU64::new(0),
    });
    let obj = Box::into_raw(resource);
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

    struct Owned(*mut Resource);
    impl Owned {
        fn header(&self) -> *const Header {
            self.0 as *const Header
        }
        fn resource(&self) -> &Resource {
            // SAFETY: ours, alive until the final release in Drop.
            unsafe { &*self.0 }
        }
    }
    impl Drop for Owned {
        fn drop(&mut self) {
            // The vtable's own release, not `com::release`: that one only decrements and never frees, so
            // calling it here would leak the object while this helper's comment claimed it was reclaimed.
            // SAFETY: the pointer came from `Box::into_raw` in `create_*`, and this is the last reference.
            unsafe { com::release_boxed::<Resource>(self.0) };
        }
    }

    /// A resource at `address`, from a description, through the entry point the device's slot holds.
    fn make(desc: xg::ResourceDesc, address: u64) -> Owned {
        let mut out: *mut c_void = core::ptr::null_mut();
        // SAFETY: our own device header and out slot.
        let hr = unsafe {
            create_placed_resource_at_address(
                device(),
                address,
                &desc,
                0x100,
                core::ptr::null(),
                &IID_RESOURCE,
                &mut out,
            )
        };
        assert_eq!(hr, com::S_OK, "placing a resource at a real address must succeed");
        Owned(out.cast::<Resource>())
    }

    /// A linear 2D texture: dimension 3, RGBA8, one mip, and the layout `xg` reads as rows.
    ///
    /// The layout is `1`, not `0x100`: `xg::sampleability` answers `InPlace` for a bare `1`, for `0` it answers
    /// `Swizzled(0)` — "no mode given" is not a promise of rows — and for a `0x1nn` encoding only when the mode
    /// byte is the linear one. The first draft of these tests asked for `0x100` and correctly got refused, which
    /// is the log line doing its job rather than a failure of `Map`.
    fn linear(width: u64, height: u32) -> xg::ResourceDesc {
        xg::ResourceDesc { dimension: 3, width, height, mips: 1, format: 28, layout: 1, ..Default::default() }
    }

    #[test]
    fn the_table_holds_the_slots_the_console_puts_them_at() {
        assert_eq!(TABLE.0.len(), 32);
        for (i, want) in [
            (0, query_interface as *const ()),
            (1, com::add_ref as *const ()),
            (2, com::release_boxed::<Resource> as *const ()),
            (7, get_device as *const ()),
            (8, map as *const ()),
            (9, unmap as *const ()),
            (10, get_desc as *const ()),
            (11, gpu_address as *const ()),
        ] {
            assert_eq!(TABLE.0[i], want, "slot {i} is not where the console puts it");
        }
        for (i, slot) in TABLE.0.iter().enumerate().skip(12) {
            assert_eq!(*slot, refused as *const (), "slot {i} should answer, not crash");
        }
        assert_eq!(std::mem::offset_of!(Resource, header), 0);
    }

    #[test]
    fn mapping_a_linear_texture_gives_the_address_the_title_placed_it_at() {
        let at = 0x0000_7fff_1234_0000u64;
        let r = make(linear(256, 256), at);
        let mut data: *mut c_void = core::ptr::null_mut();
        // SAFETY: ours, and an out slot we own.
        assert_eq!(unsafe { map(r.header(), 0, core::ptr::null(), &mut data) }, com::S_OK);
        assert_eq!(data as u64, at, "Map must give back the title's own bytes, not a copy of them");
        assert_eq!(r.resource().maps(), 1, "and the map must be visible to the layer's own bookkeeping");
        assert_eq!(r.resource().footprint(), 262144, "the footprint agreed at creation");
    }

    #[test]
    fn mapping_a_later_mip_walks_the_chain() {
        let at = 0x0000_7fff_4321_0000u64;
        let mut desc = linear(256, 256);
        desc.mips = 2;
        let r = make(desc, at);
        let mut first: *mut c_void = core::ptr::null_mut();
        let mut second: *mut c_void = core::ptr::null_mut();
        // SAFETY: ours.
        unsafe {
            assert_eq!(map(r.header(), 0, core::ptr::null(), &mut first), com::S_OK);
            assert_eq!(map(r.header(), 1, core::ptr::null(), &mut second), com::S_OK);
        }
        assert_eq!(first as u64, at);
        // 256x256 rgba8 is 262 144 bytes, and the 128x128 level follows it in the chain.
        assert_eq!(second as u64, at + 262144, "subresource 1 is the next mip, not the same address");
        // One past the last subresource is refused, not answered with a wild pointer.
        let mut beyond: *mut c_void = &mut 1u8 as *mut u8 as *mut c_void;
        // SAFETY: ours.
        assert_eq!(unsafe { map(r.header(), 2, core::ptr::null(), &mut beyond) }, com::E_INVALIDARG);
        assert!(beyond.is_null(), "a refused Map must not leave a pointer behind");
    }

    #[test]
    fn bytes_that_are_not_rows_are_refused_rather_than_returned() {
        // Layout 0 is "no mode given", which for a 2D texture the console reads as a swizzle. Handing those
        // bytes to the CPU would look like pixels and be wrong ones, so the answer is a refusal.
        let mut desc = linear(256, 256);
        desc.layout = 0;
        let r = make(desc, 0x0000_7fff_0000_1000);
        let mut data: *mut c_void = &mut 1u8 as *mut u8 as *mut c_void;
        // SAFETY: ours.
        assert_eq!(unsafe { map(r.header(), 0, core::ptr::null(), &mut data) }, com::E_INVALIDARG);
        assert!(data.is_null());
        assert_eq!(r.resource().maps(), 0, "a refusal is not a mapping");
    }

    #[test]
    fn the_shape_xg_does_not_read_as_a_texture_maps_whole_only() {
        // Dimension 1 is what a buffer looks like in the numbering we have seen, and `xg` reports it
        // `NotATexture`. The whole resource is subresource 0 and its bytes are its address.
        let buffer = xg::ResourceDesc { dimension: 1, width: 4096, ..Default::default() };
        let at = 0x0000_7fff_0000_2000u64;
        let r = make(buffer, at);
        let mut data: *mut c_void = core::ptr::null_mut();
        // SAFETY: ours.
        assert_eq!(unsafe { map(r.header(), 0, core::ptr::null(), &mut data) }, com::S_OK);
        assert_eq!(data as u64, at);
        let mut other: *mut c_void = &mut 1u8 as *mut u8 as *mut c_void;
        // SAFETY: ours.
        assert_eq!(unsafe { map(r.header(), 1, core::ptr::null(), &mut other) }, com::E_INVALIDARG);
        assert!(other.is_null());
    }

    #[test]
    fn the_description_comes_back_as_it_went_in() {
        let desc = linear(640, 360);
        let r = make(desc, 0x0000_7fff_0000_3000);
        let mut out = xg::ResourceDesc::default();
        // SAFETY: ours; `GetDesc` returns the caller's slot because the struct is returned by value.
        let back = unsafe { get_desc(&mut out, r.header()) };
        assert!(std::ptr::eq(back, &out), "the return value is the caller's own slot");
        assert_eq!(out.width, 640);
        assert_eq!(out.height, 360);
        assert_eq!(out.format, 28);
        assert_eq!(out.layout, 1, "the layout the description carried is the one it is told about");
    }

    #[test]
    fn no_import_means_no_gpu_address() {
        let r = make(linear(256, 256), 0x0000_7fff_0000_4000);
        // SAFETY: ours.
        assert_eq!(unsafe { gpu_address(r.header()) }, 0, "an address nobody mapped is not an address");
    }

    #[test]
    fn a_placement_with_no_address_or_no_description_is_refused() {
        let mut out: *mut c_void = core::ptr::null_mut();
        // SAFETY: our own out slot; the nulls are what is under test.
        assert_eq!(
            unsafe {
                create_placed_resource_at_address(
                    device(),
                    0,
                    &linear(256, 256),
                    0,
                    core::ptr::null(),
                    &IID_RESOURCE,
                    &mut out,
                )
            },
            com::E_INVALIDARG,
            "address 0 is a bug in the caller, not a placement"
        );
        assert!(out.is_null());
        assert_eq!(
            unsafe {
                create_placed_resource_at_address(
                    device(),
                    0x1000_0000,
                    core::ptr::null(),
                    0,
                    core::ptr::null(),
                    &IID_RESOURCE,
                    &mut out,
                )
            },
            com::E_INVALIDARG,
            "no description means no size, and a resource with no size is nothing"
        );
        assert!(out.is_null());
    }

    #[test]
    fn an_unmapped_read_range_does_not_move_the_pointer() {
        // The range says which bytes the CPU will touch. With one copy there is nothing for it to change, and a
        // pointer offset by `begin` would be a different byte than the subresource's first.
        let at = 0x0000_7fff_0000_5000u64;
        let r = make(linear(256, 256), at);
        let range = Range { begin: 64, end: 128 };
        let mut data: *mut c_void = core::ptr::null_mut();
        // SAFETY: ours.
        assert_eq!(unsafe { map(r.header(), 0, &range, &mut data) }, com::S_OK);
        assert_eq!(data as u64, at, "the range is a hint, not an offset");
        // And `Unmap` returns nothing at all, so the only test is that calling it does not corrupt the count.
        // SAFETY: ours.
        unsafe { unmap(r.header(), 0, core::ptr::null()) };
        assert_eq!(r.resource().maps(), 1);
    }
}
