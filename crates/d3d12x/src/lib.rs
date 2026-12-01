//! `d3d12_xs.dll` — where the title asks for a graphics device, and where it asks what its graphics
//! addresses are.
//!
//! The title imports exactly three functions from this DLL, and a fourth arrives from a DLL the title
//! ships alongside it. What each one gets:
//!
//! | import | ours |
//! |---|---|
//! | `D3D12ConfigureVirtualMemoryX` | **implemented** — it states the UMA design and needs nothing else |
//! | `D3D12XboxCreateDevice` | **implemented** — it hands out our own console-shaped device |
//! | `D3D12SerializeVersionedRootSignature` | refused, with the reason below |
//! | `D3D12CreateRootSignatureDeserializer` | refused — the upscaler imports it, and an import that cannot be resolved is a load failure for the whole process where a refusal is one feature that does not run |
//!
//! # The one that is fully honoured
//!
//! `D3D12ConfigureVirtualMemoryX` is called before any graphics allocation, and it *asks us* what
//! range of addresses the GPU's page tables will cover. Answering it is the whole memory design in
//! two words: on this layer a graphics address **is** a CPU address, because the title's memory is one
//! pool of host RAM that the card samples through imported host allocations. There is no separate GPU
//! address space to carve out, so the answer is the process's own user-space window, and every address
//! the title later hands a command list is one its own pointers could hold.
//!
//! # Why the device is ours rather than the host's
//!
//! The obvious move for `D3D12XboxCreateDevice` is to forward to the host's `D3D12CreateDevice` and be
//! done. It does not work, and the reason is the largest single piece of work in this project: **the
//! device the title expects is not the host's device.** It was compiled against the console's D3D12,
//! whose interfaces carry different vtables — the console exposes `ID3D12Device11`, whose table is not
//! the PC's, and one working implementation of this title answers the call by emulating the console
//! object graph itself (device, command list, queue, each with the extra methods) and using the host's
//! D3D12 underneath only where it draws. Forwarding the pointer would give the title a host
//! `ID3D12Device` whose slot 3 is not the method slot 3 means to it, which is not a failure but a jump
//! to the wrong address on the first call.
//!
//! So the call returns [`device::DEVICE`], whose table answers the slots that have been built and
//! refuses every other one **by number**, once each. That refusal is the design of this whole surface:
//! the first time the title creates a device, the log becomes a list of the device methods it calls,
//! in the order it calls them, and that list is what the next hundred slots get built against. What it
//! does not do is pretend. A plausible pointer with the wrong table behind it is not a failure the
//! title can report.
//!
//! # What is left of the root signature path
//!
//! `D3D12SerializeVersionedRootSignature` is still refused, but the reason has changed shape, and the difference
//! is worth writing down because it changed what the work is. It used to be *we do not know the format*:
//! Microsoft's serialized root signature appears in no header, which is why a working implementation of this
//! title hands the description to the host's real `d3d12.dll` and never parses the bytes at all. There is no
//! host `d3d12.dll` in a Linux-only layer, and the title imports **our** serializer — one of the three graphics
//! entry points it asks for. So the blob is written by us and read by us, and the format is ours to choose.
//!
//! That choice is made and recorded in `crates/device/src/root.rs`: a flat, fixed-stride container with the
//! counts stated in its header and no pointers to fix up, parsed by a reader that refuses a container lying
//! about its own length and identifies a foreign blob by its first four bytes rather than parsing it as ours.
//! Nothing shipped disagrees with that freedom — neither the executable nor the upscaler that imports the
//! deserializer contains a `RSG1` or `RSG2` fourcc, so no pre-baked blob is waiting for us.
//!
//! What remains is a bounded translation rather than an archaeology: read the public description structs at the
//! offsets the header gives, write the container, hand back a blob. The failure mode is still the one to
//! respect — a near-miss is not an error but a root signature whose parameters are somebody else's, surfacing
//! three frames later as a draw reading the wrong constants — so the translation, when it lands, inherits the
//! same rule the parser follows: refuse rather than guess.
//!
//! The consequence for a first frame, restated because it decides what to build next: the device hands out root
//! signatures now (`CreateRootSignature`, slot 16), so the missing link is the serializer above it. Without that
//! there is no root signature, without a root signature the title cannot build a pipeline state, and without a
//! pipeline state nothing is drawn. The longest pole remains turning the console's shaders into something this
//! card executes; this is the second-longest, and both are now measured in known work instead of unknown format.

// The names are the API's, spelled as the title's import table spells them.
#![allow(non_snake_case)]

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

/// A Windows `HRESULT`.
pub type HResult = i32;

const S_OK: HResult = 0;
const E_INVALIDARG: HResult = 0x8007_0057_u32 as i32;
const E_NOTIMPL: HResult = 0x8000_4001_u32 as i32;

/// A COM interface identifier. The device crate owns the graphics ones; this is the same sixteen bytes
/// the rest of COM uses.
pub use kaicom::Iid;

/// The device identifiers and the level lookup, from the crate that answers them.
pub use device::{DEVICE_LEVELS, IID_DEVICE, level_of as device_level};

/// Set when the title creates its device as `ID3D12Device11`: its command lists and queues then carry
/// the newer layouts too. Recorded at creation and kept for the life of the process, because the
/// creation interface is the only visible sign of it — there is no later call that says which tables a
/// title was compiled against.
static NEWER_LAYOUTS: AtomicBool = AtomicBool::new(false);

/// Whether the title asked for its device as level 11.
pub fn newer_layouts() -> bool {
    NEWER_LAYOUTS.load(Ordering::Relaxed)
}

/// `D3D12ConfigureVirtualMemoryX`'s structure: three inputs describing console structures we do not
/// have, and two outputs naming the address range graphics addresses fall in.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VirtualMemory {
    pub flags: u32,
    /// The GPU page table size, in 4 MiB pages.
    pub page_table_pages: u32,
    /// Memory kept across title processes for the frame buffer.
    pub preserved_bytes: u32,
    _pad: u32,
    /// Out: the lowest graphics address the title may use.
    pub lowest: u64,
    /// Out: the highest.
    pub highest: u64,
}

const _: () = assert!(std::mem::size_of::<VirtualMemory>() == 0x20);
const _: () = assert!(std::mem::offset_of!(VirtualMemory, lowest) == 0x10);
const _: () = assert!(std::mem::offset_of!(VirtualMemory, highest) == 0x18);

/// The process's own user-space window.
///
/// On Windows this is what `GetSystemInfo` reports; the struct is declared here rather than pulled in
/// as a dependency, which means its layout is an assumption, so the values are sanity-checked and the
/// canonical x64 window is used if they come back nonsense. Which way it went is printed once, so the
/// ordinary log answers whether the assumption held instead of leaving a wrong range in silence.
fn user_space() -> (u64, u64) {
    const FALLBACK: (u64, u64) = (0x0001_0000, 0x7fff_ffff_ffff);
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemInfo {
            oem: u32,
            page_size: u32,
            min_app: usize,
            max_app: usize,
            active_mask: usize,
            processors: u32,
            processor_type: u32,
            allocation_granularity: u32,
            level: u16,
            revision: u16,
        }
        unsafe extern "system" {
            fn GetSystemInfo(info: *mut SystemInfo);
        }
        // SAFETY: our own zeroed buffer, sized as declared.
        let mut info: SystemInfo = unsafe { std::mem::zeroed() };
        // SAFETY: passing a valid pointer to a function that fills it in.
        unsafe { GetSystemInfo(&mut info) };
        let (lo, hi) = (info.min_app as u64, info.max_app as u64);
        if lo >= 0x1000 && hi > lo && hi < (1 << 48) {
            return (lo, hi);
        }
        say_once("GetSystemInfo gave an implausible range; using the canonical x64 user window");
    }
    #[cfg(not(windows))]
    {}
    FALLBACK
}

fn say_once(what: &str) {
    static SPOKE: AtomicBool = AtomicBool::new(false);
    if !SPOKE.swap(true, Ordering::Relaxed) {
        println!("d3d12x: {what}");
    }
}

/// `D3D12ConfigureVirtualMemoryX(config)` — see [`VirtualMemory`]. Implemented, not refused: it asks
/// a question we have a real answer to, and answering it correctly is what lets the title believe its
/// graphics addresses are its own pointers.
///
/// # Safety
///
/// `config` must be the title's own structure or null.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "win64" fn D3D12ConfigureVirtualMemoryX(config: *mut VirtualMemory) -> HResult {
    // SAFETY: the caller's contract, checked below by the null test.
    let Some(config) = (unsafe { config.as_mut() }) else {
        return E_INVALIDARG;
    };
    let (lowest, highest) = user_space();
    config.lowest = lowest;
    config.highest = highest;
    println!(
        "d3d12x: graphics virtual memory {lowest:#x}..={highest:#x}; inputs flags {:#x}, {} x 4 MiB pages, {:#x} preserved",
        config.flags, config.page_table_pages, config.preserved_bytes
    );
    S_OK
}

/// `D3D12XboxCreateDevice(adapter, parameters, iid, out)` — hands out **our** device object.
///
/// It does not forward to the host's `D3D12CreateDevice`, for the reason in the module comment: the
/// title's vtable is the console's, and a host pointer would mean slot 3 is not the method slot 3 means
/// to it. What it hands back today answers the object methods, `GetNodeCount`, `SetName` and
/// `CheckFeatureSupport`, and refuses every other slot **by name** — which is the point. The first time
/// this title creates a device, the log becomes a list of the device methods it actually calls, in the
/// order it calls them, and that list is what the next hundred slots get built against.
///
/// # Safety
///
/// `parameters`, `iid` and `out` must be the title's own memory or null.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "win64" fn D3D12XboxCreateDevice(
    adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut *mut c_void,
) -> HResult {
    let _ = adapter;
    if parameters.is_null() || iid.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: all three checked non-null above.
    let (version, level) = unsafe { (parameters.read(), device_level(iid)) };
    if level == Some(11) {
        NEWER_LAYOUTS.store(true, Ordering::Relaxed);
    }
    say_once(&format!(
        "device request, version {version:#x}, {}",
        match level {
            None => "an unknown interface".to_string(),
            Some(0) => "ID3D12Device".to_string(),
            Some(n) => format!("level {n}"),
        }
    ));
    // SAFETY: the caller's contract on `iid` and `out`; `out` is a slot for one pointer either way,
    // and `device::create` nulls it when it refuses.
    unsafe { device::create(iid, out.cast()) }
}

/// `D3D12SerializeVersionedRootSignature(desc, out, out_error)` — refused, for the reason in the
/// module comment: the console description has to become host bytecode, and a near-miss there is a
/// wrong root signature rather than an error.
///
/// # Safety
///
/// `desc` must be the title's description; `out` must be writable room for one pointer or null.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "win64" fn D3D12SerializeVersionedRootSignature(
    desc: *const c_void,
    out: *mut *mut c_void,
    error: *mut *mut c_void,
) -> HResult {
    let _ = desc;
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null above.
    unsafe { *out = std::ptr::null_mut() };
    if !error.is_null() {
        // SAFETY: checked non-null above.
        unsafe { *error = std::ptr::null_mut() };
    }
    say_once("root signature serialization refused; the console-to-host translation is not built");
    E_NOTIMPL
}

/// `D3D12CreateRootSignatureDeserializer(blob, size, iid, out)` — refused, with the request written
/// down.
///
/// A deserializer hands back a root-signature *description* parsed out of a serialized blob, and the
/// console's serialized form is not the host's. Parsing it wrong does not fail loudly: it hands the
/// caller a root signature whose parameters are somebody else's, which surfaces as a draw that reads
/// the wrong constants. So the answer is a refusal.
///
/// The name existing is the point. `amd_fidelityfx_upscaler_xbox.dll` — a binary the title ships —
/// imports it, and an import that cannot be resolved is a load failure for the whole process, while a
/// refusal is one feature that does not run. This is the same trade `crates/xcrd` makes.
///
/// The reference forwards this call to a host `d3d12.dll`. There is no host D3D12 here yet — that is
/// the placement question, undecided — so the log records the blob size and the interface identifier
/// asked for, and the first launch tells us which interface the upscaler wants and how big its blobs
/// are. That is where a real implementation starts.
///
/// # Safety
///
/// Every pointer is checked for null; the only memory read is the 16 bytes of the identifier.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "win64" fn D3D12CreateRootSignatureDeserializer(
    blob: *const c_void,
    size: usize,
    iid: *const u8,
    out: *mut *mut c_void,
) -> HResult {
    if blob.is_null() || size == 0 || iid.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null above. Refusing with a dirty out slot would let a caller that ignores
    // the result use whatever its memory happened to hold.
    unsafe { out.write(std::ptr::null_mut()) };
    // SAFETY: the caller passes sixteen bytes for an interface identifier.
    let bytes = unsafe { std::slice::from_raw_parts(iid, 16) };
    let mut ident = String::with_capacity(32);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(ident, "{byte:02x}");
    }
    say_once(&format!(
        "D3D12CreateRootSignatureDeserializer refused: a {size}-byte blob, interface {ident} — \
         the console's serialized form is not the host's, and there is no host D3D12 to forward to yet"
    ));
    E_NOTIMPL
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_range_is_a_real_window() {
        let mut v = VirtualMemory {
            flags: 1,
            page_table_pages: 512,
            preserved_bytes: 0x2000_0000,
            ..Default::default()
        };
        // SAFETY: our own structure.
        let hr = unsafe { D3D12ConfigureVirtualMemoryX(&mut v) };
        assert_eq!(hr, S_OK);
        assert!(v.lowest < v.highest, "an empty address range would stop every allocation");
        assert!(v.highest < 1 << 48, "graphics addresses must stay in canonical user space");
        // The inputs are the title's; reading them must not disturb them.
        assert_eq!((v.flags, v.page_table_pages, v.preserved_bytes), (1, 512, 0x2000_0000));
    }

    #[test]
    fn a_null_configuration_is_refused() {
        // SAFETY: null, which is the case under test.
        assert_eq!(unsafe { D3D12ConfigureVirtualMemoryX(std::ptr::null_mut()) }, E_INVALIDARG);
    }

    #[test]
    fn the_base_device_interface_is_recognised_as_level_zero() {
        // SAFETY: identifiers on the stack.
        assert_eq!(unsafe { device_level(&IID_DEVICE) }, Some(0));
    }

    #[test]
    fn the_ninth_entry_is_device_11_and_not_device_9() {
        // The console table skips 9 and 10; reading the index as the level would name it wrong and
        // then apply the older layouts to a title that needs the newer ones.
        // SAFETY: identifiers on the stack.
        assert_eq!(unsafe { device_level(&DEVICE_LEVELS[8]) }, Some(11));
        // SAFETY: as above.
        assert_eq!(unsafe { device_level(&DEVICE_LEVELS[0]) }, Some(1));
        // SAFETY: as above.
        assert_eq!(unsafe { device_level(&DEVICE_LEVELS[7]) }, Some(8));
    }

    #[test]
    fn an_unknown_interface_is_not_a_device() {
        let other = kaicom::guid(0xdead_beef, 0x0001, 0x0002, [0; 8]);
        // SAFETY: an identifier on the stack.
        assert_eq!(unsafe { device_level(&other) }, None);
    }

    #[test]
    fn a_device_request_hands_back_the_device_and_the_right_level_flag() {
        let params = [0x0002_0004u32, 0, 0, 0];
        let mut p: *mut c_void = std::ptr::without_provenance_mut(0x1);
        // SAFETY: our own memory throughout.
        let hr = unsafe {
            D3D12XboxCreateDevice(std::ptr::null(), params.as_ptr(), &DEVICE_LEVELS[8], &mut p)
        };
        assert_eq!(hr, S_OK);
        assert!(!p.is_null(), "the title has a device now");
        assert_eq!(
            p,
            std::ptr::from_ref(&device::DEVICE).cast_mut().cast::<c_void>(),
            "and it is our device, not a host one"
        );
        assert!(newer_layouts(), "asking as level 11 is the sign the newer layouts apply");
    }

    #[test]
    fn a_request_for_an_unknown_interface_gets_null_and_no_device() {
        let params = [0x0002_0004u32];
        let other = kaicom::guid(0xdead_beef, 0x0001, 0x0002, [0; 8]);
        let mut p: *mut c_void = std::ptr::without_provenance_mut(0x1);
        // SAFETY: our own memory.
        let hr = unsafe { D3D12XboxCreateDevice(std::ptr::null(), params.as_ptr(), &other, &mut p) };
        assert_eq!(hr, kaicom::E_NOINTERFACE);
        assert!(p.is_null(), "a refusal must not leave a plausible device behind");
    }

    #[test]
    fn a_missing_parameter_or_identifier_is_invalid_not_unimplemented() {
        let mut p: *mut c_void = std::ptr::null_mut();
        let iid = IID_DEVICE;
        // SAFETY: nulls, which is the case under test.
        assert_eq!(
            unsafe {
                D3D12XboxCreateDevice(std::ptr::null(), std::ptr::null(), &iid, &mut p)
            },
            E_INVALIDARG
        );
        // SAFETY: as above.
        assert_eq!(
            unsafe {
                D3D12XboxCreateDevice(
                    std::ptr::null(),
                    params_null().as_ptr(),
                    std::ptr::null(),
                    &mut p
                )
            },
            E_INVALIDARG
        );
    }

    fn params_null() -> [u32; 1] {
        [0x0002_0004]
    }

    #[test]
    fn the_root_signature_call_refuses_both_outputs_cleanly() {
        let mut blob: *mut c_void = std::ptr::without_provenance_mut(0x1);
        let mut err: *mut c_void = std::ptr::without_provenance_mut(0x2);
        let desc = [0u8; 32];
        // SAFETY: our own memory.
        let hr = unsafe {
            D3D12SerializeVersionedRootSignature(desc.as_ptr().cast(), &mut blob, &mut err)
        };
        assert_eq!(hr, E_NOTIMPL);
        assert!(blob.is_null() && err.is_null());
        // SAFETY: a null out pointer is the caller's error, not ours.
        assert_eq!(
            unsafe {
                D3D12SerializeVersionedRootSignature(desc.as_ptr().cast(), std::ptr::null_mut(), std::ptr::null_mut())
            },
            E_INVALIDARG
        );
    }

    #[test]
    fn a_deserializer_request_is_refused_without_leaving_a_pointer_behind() {
        let blob = [0u8; 8];
        let iid = [0u8; 16];
        let mut out = 0x1234_usize as *mut c_void;
        // SAFETY: our own function, with buffers that live for this scope.
        let hr = unsafe {
            D3D12CreateRootSignatureDeserializer(blob.as_ptr().cast(), blob.len(), iid.as_ptr(), &mut out)
        };
        assert_eq!(hr, E_NOTIMPL);
        assert!(out.is_null(), "a refusal must not leave the caller's slot dirty");
        // SAFETY: as above, with each argument nulled in turn.
        assert_eq!(
            unsafe {
                D3D12CreateRootSignatureDeserializer(
                    std::ptr::null(),
                    8,
                    iid.as_ptr(),
                    &mut out,
                )
            },
            E_INVALIDARG,
            "a null blob is a bad argument, not a refusal"
        );
        // SAFETY: as above.
        assert_eq!(
            unsafe {
                D3D12CreateRootSignatureDeserializer(
                    blob.as_ptr().cast(),
                    0,
                    iid.as_ptr(),
                    &mut out,
                )
            },
            E_INVALIDARG,
            "an empty blob is malformed, and refusing it costs the caller nothing"
        );
    }

}
