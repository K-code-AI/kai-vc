//! `XCRDAPI.dll` — the console's compression runtime, reached through `DStorageGetFactory`.
//!
//! # What we know about this one
//!
//! One function, imported by name, and no way to see which interface the title asks for without running
//! it. On a PC that entry point is DirectStorage's factory: the caller passes an interface identifier and
//! gets back a factory that opens compressed containers and hands GPU decompression jobs to the graphics
//! driver. On console the same name is the compression runtime, which is a container format and a
//! decompression path we have no specification for.
//!
//! So this file does two things and refuses the third.
//!
//! **It answers with the console's own "not available".** `E_NOTIMPL` is what a DirectStorage runtime
//! returns when the feature is not there, and a title that has a fallback — read the file and decompress
//! it on the CPU, or use the asset in whatever uncompressed form it also ships — takes that branch and
//! carries on. Handing back a half-made factory whose every method then fails would produce the same
//! outcome after three more calls, and would hide which call was the one that mattered.
//!
//! **It writes down the identifier it was given.** That is the reason the refusal is worth a crate of its
//! own rather than a line in a stub file: the first launch will say which interface the title wanted, and
//! that single line is what a real implementation would start from. Without it, the first launch tells us
//! only that something around compression did not work.
//!
//! **It does not guess the layout.** No interface identifier is baked in here, because an identifier
//! invented from memory is worse than none: a comparison against a wrong GUID answers "not this one" with
//! total confidence, and the log then points away from the truth.
//!
//! # The rule
//!
//! Nothing here may panic; the caller is Windows. The output pointer is nulled on every failure, because a
//! title that ignores the `HRESULT` and uses the factory pointer it was promised would otherwise use
//! whatever its variable happened to contain — the same rule every refusal in this layer follows.

// The name is the API's, spelled as the title's import table spells it.
#![allow(non_snake_case)]

use core::ffi::c_void;

/// A Windows `HRESULT`.
pub type HResult = i32;

const E_POINTER: HResult = 0x8000_4003_u32 as i32;
const E_INVALIDARG: HResult = 0x8007_0057_u32 as i32;
const E_NOTIMPL: HResult = 0x8000_4001_u32 as i32;

/// A COM interface identifier, sixteen bytes in the mixed-endian form the headers write.
pub type Iid = [u8; 16];

/// Formats an identifier the way the headers and debuggers do, so the log line can be grepped against
/// DirectStorage's own documentation.
fn text(iid: &Iid) -> String {
    // The first three fields are little-endian, the last eight bytes are not. Getting this wrong produces
    // an identifier that looks plausible and matches nothing, which is the failure mode worth a comment.
    let a = u32::from_le_bytes(iid[0..4].try_into().unwrap_or([0; 4]));
    let b = u16::from_le_bytes(iid[4..6].try_into().unwrap_or([0; 2]));
    let c = u16::from_le_bytes(iid[6..8].try_into().unwrap_or([0; 2]));
    // The last eight bytes are two groups — **two** bytes, then six — written without separators inside
    // each. Splitting them four and four, or hyphenating every byte, both produce something that looks
    // right and matches nothing in any documentation.
    let mut group = String::new();
    for byte in &iid[8..10] {
        group.push_str(&format!("{byte:02X}"));
    }
    let mut node = String::new();
    for byte in &iid[10..] {
        node.push_str(&format!("{byte:02X}"));
    }
    format!("{a:08X}-{b:04X}-{c:04X}-{group}-{node}")
}

/// `DStorageGetFactory(interface, out_factory)`.
///
/// # Safety
///
/// `iid` must be room for sixteen bytes or null; `out` must be room for one pointer or null.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn DStorageGetFactory(iid: *const Iid, out: *mut *mut c_void) -> HResult {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: checked non-null above; nothing is handed back, so the null is the whole answer.
    unsafe { out.write(std::ptr::null_mut()) };
    if iid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null above.
    let iid = unsafe { *iid };
    if !SPOKEN.swap(true, std::sync::atomic::Ordering::Relaxed) {
        println!(
            "xcrd: no compression runtime here; the title asked for {want} and got E_NOTIMPL \
             — if assets fail to load, this is the line to start from",
            want = text(&iid)
        );
    }
    E_NOTIMPL
}

/// Whether the refusal has been logged yet, so a title that retries every level load says it once.
static SPOKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_factory_is_refused_and_the_caller_is_left_holding_nothing() {
        // An identifier in the shape DirectStorage's own factory uses, written out here rather than
        // imported, because what is under test is that we answer it — not which one it is.
        let iid: Iid = [
            0x71, 0xFC, 0xCB, 0xEC, 0x8E, 0xFA, 0x8E, 0x4C, 0xB6, 0x0B, 0xDB, 0x4, 0x18, 0x6F, 0xE8, 0x93,
        ];
        let mut factory: *mut c_void = std::ptr::without_provenance_mut(0x1);
        // SAFETY: our own identifier and slot.
        assert_eq!(unsafe { DStorageGetFactory(&iid, &mut factory) }, E_NOTIMPL);
        assert!(
            factory.is_null(),
            "a refusal must empty the slot, not leave the caller's old value in it"
        );
    }

    #[test]
    fn a_null_out_pointer_is_the_caller_error_and_a_null_identifier_is_not_read() {
        // SAFETY: nulls, which is the case under test.
        assert_eq!(
            unsafe { DStorageGetFactory(std::ptr::null(), std::ptr::null_mut()) },
            E_POINTER
        );
        let mut factory: *mut c_void = std::ptr::without_provenance_mut(0x2);
        // SAFETY: as above; the identifier is null and must not be dereferenced.
        assert_eq!(unsafe { DStorageGetFactory(std::ptr::null(), &mut factory) }, E_INVALIDARG);
        assert!(factory.is_null(), "still emptied, still nothing to use");
    }

    #[test]
    fn an_identifier_prints_the_way_a_debugger_would() {
        // {12345678-1234-1234-89ABCDEF01234567}: the first three fields little-endian, the tail not.
        let iid: Iid = [
            0x78, 0x56, 0x34, 0x12, 0x34, 0x12, 0x34, 0x12, 0x89, 0xAB, 0xCD, 0xEF, 0x01, 0x23, 0x45, 0x67,
        ];
        assert_eq!(text(&iid), "12345678-1234-1234-89AB-CDEF01234567");
    }
}
