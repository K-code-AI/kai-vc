//! The Windows side of the DLL: a backing that asks the operating system for memory, and the entry
//! point that installs it.
//!
//! Compiled only for a Windows target with the `dll` feature, which is how this file gets to exist
//! without the Linux build carrying any of it. It is cross-compiled and its exports have been checked
//! against the title's import table; **it has not been booted by the title**, and the probe example
//! is what runs it here.

use crate::exports::Backing;
use crate::{MemoryBasicInformation, HUGE};
use core::ffi::c_void;

const MEM_COMMIT: u32 = 0x0000_1000;
const MEM_RESERVE: u32 = 0x0000_2000;
const MEM_RELEASE: u32 = 0x0000_8000;
const PAGE_READWRITE: u32 = 0x04;
// No `DLL_PROCESS_ATTACH`, and no `DllMain` above it: a Rust cdylib's exported `DllMain` is never
// called, because the CRT enters `_DllMainCRTStartup` instead — see the note in `lib.rs`.

// The host's report on one address, for `XMemVirtualQuery`. An extern block takes no doc comment,
// so the contract is a plain one: `process` must be a valid process handle and `buffer` room for
// `size` bytes.
unsafe extern "system" {
    fn VirtualQueryEx(
        process: *mut c_void,
        address: *const c_void,
        buffer: *mut c_void,
        size: usize,
    ) -> usize;
}

/// Ask the host what it thinks of an address. None when it will not say, which the caller treats as
/// "nothing to relay" rather than as an empty answer.
pub fn query(process: *mut c_void, address: *const c_void) -> Option<MemoryBasicInformation> {
    // SAFETY: a zeroed structure of the right size, filled by the host, which writes only what fits.
    let mut info: MemoryBasicInformation = unsafe { std::mem::zeroed() };
    // SAFETY: the caller's contract on `process`; the buffer and its length are ours and agree.
    let written = unsafe {
        VirtualQueryEx(
            process,
            address,
            std::ptr::addr_of_mut!(info).cast(),
            std::mem::size_of::<MemoryBasicInformation>(),
        )
    };
    (written >= std::mem::size_of::<MemoryBasicInformation>()).then_some(info)
}

unsafe extern "system" {
    fn VirtualAlloc(address: *mut c_void, size: usize, alloc_type: u32, protect: u32) -> *mut c_void;
    fn VirtualFree(address: *mut c_void, size: usize, free_type: u32) -> i32;
}

/// Memory from `VirtualAlloc`, kept 2 MB aligned the only way that works without a privilege.
///
/// `VirtualAlloc` hands back 64 KB granularity, and this pool needs 2 MB: every range the title gets
/// has to be one the write watch can cover at huge-page granularity, because the same range at 4 KB
/// pages costs about 400 times as much to re-arm. `MEM_LARGE_PAGES` would give the alignment directly
/// and needs `SE_MANAGE_VOLUME_NAME` plus locked physical memory, which is a worse trade on a machine
/// the owner also uses. So: reserve wider than needed, then commit an aligned window inside the
/// reservation. The reservation is what gets freed, and releasing it drops the commit with it.
pub(crate) struct VirtualBacking {
    /// `(reservation, committed address, size)` for everything outstanding. The reservation is kept
    /// because `VirtualFree` wants it, not the committed address we handed out.
    live: Vec<(usize, usize, usize)>,
}

impl VirtualBacking {
    pub(crate) fn new() -> VirtualBacking {
        VirtualBacking { live: Vec::new() }
    }
}

impl Default for VirtualBacking {
    fn default() -> VirtualBacking {
        VirtualBacking::new()
    }
}

impl Backing for VirtualBacking {
    fn reserve(&mut self, size: usize, align: usize) -> Option<usize> {
        if size == 0 || !size.is_multiple_of(HUGE) {
            return None;
        }
        let align = align.max(HUGE);
        // Reserve first, with a whole extra alignment window so an aligned commit always fits.
        // SAFETY: a null address asks the system to choose; a null return is handled below.
        let reservation =
            unsafe { VirtualAlloc(std::ptr::null_mut(), size + align, MEM_RESERVE, PAGE_READWRITE) };
        if reservation.is_null() {
            return None;
        }
        let base = reservation as usize;
        let at = (base + align - 1) & !(align - 1);
        // SAFETY: `at` lies inside the reservation we just took, and `size` was bounded so the
        // commit cannot run past its end.
        let committed = unsafe { VirtualAlloc(at as *mut c_void, size, MEM_COMMIT, PAGE_READWRITE) };
        if committed.is_null() {
            // SAFETY: releasing our own reservation, whole.
            unsafe { VirtualFree(reservation, 0, MEM_RELEASE) };
            return None;
        }
        self.live.push((base, at, size));
        Some(at)
    }

    fn release(&mut self, address: usize, _size: usize) -> bool {
        let Some(index) = self.live.iter().position(|(_, at, _)| *at == address) else {
            return false;
        };
        let (reservation, _, _) = self.live.swap_remove(index);
        // Size zero with `MEM_RELEASE` gives back the reservation and everything committed inside it.
        // SAFETY: `reservation` came from our own `VirtualAlloc` and is released once, because the
        // entry is removed from `live` before the call.
        let released = unsafe { VirtualFree(reservation as *mut c_void, 0, MEM_RELEASE) };
        released != 0
    }

    /// Not wired on Windows either, for the same reason as on Linux: these calls name frames that
    /// have to be moved onto addresses the title chose, and until that exists the honest answer is
    /// FALSE. See `crates/host`'s backing.
    fn allocate_pages(&mut self, _count: &mut usize, _slots: &mut [usize]) -> bool {
        false
    }

    fn free_pages(&mut self, _pages: &[usize]) -> bool {
        false
    }

    fn map_at(&mut self, _address: usize, _pages: &[usize]) -> Option<usize> {
        None
    }

    fn map_scatter(&mut self, _addresses: &[usize], _pages: &[usize]) -> bool {
        false
    }
}

// There is no `DllMain` here, and that is a finding rather than an omission. A first draft installed
// the state at `DLL_PROCESS_ATTACH`, which is where a Windows DLL should do it; under Wine the probe
// resolved all twelve names and then reported a working-set limit of zero, because the CRT we link
// against enters at `_DllMainCRTStartup` and does not call a `DllMain` the DLL exports. The state
// now installs itself on first use - see `crate::exports::state`.
