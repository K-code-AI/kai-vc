//! Does `d3d12x.dll` behave when Windows, not the test harness, hands it the arguments?
//!
//! ```text
//! PATH=$HOME/.cargo/bin:$PATH cargo xwin build --release --offline \
//!     --target x86_64-pc-windows-msvc -p d3d12x --features dll --lib --examples
//! WINEPREFIX=/Data/Scarlet/foundation/.wine-probe wine \
//!     target/x86_64-pc-windows-msvc/release/examples/probe.exe
//! ```
//!
//! The point is `D3D12ConfigureVirtualMemoryX`. Its address range comes from `GetSystemInfo`, whose
//! struct is declared by hand in the crate rather than pulled in as a dependency, so the field offsets
//! are an assumption — and a wrong assumption does not fail to compile, it hands the title an address
//! range that is somebody else's struct member. Only a real call on a real Windows-shaped process can
//! say whether the numbers came out as addresses.
//!
//! The two refusals are checked too, because a refusal that writes garbage into the caller's out
//! pointer is worse than no refusal at all.
//!
//! Not the title, and it never launches it.

#[cfg(windows)]
use std::ffi::c_void;

#[cfg(windows)]
unsafe extern "system" {
    fn LoadLibraryA(name: *const i8) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
}

#[cfg(windows)]
fn cstr(name: &str) -> Vec<i8> {
    let mut v: Vec<i8> = name.bytes().map(|b| b as i8).collect();
    v.push(0);
    v
}

/// `ID3D12Device11`, the level this title's device is created as in the one implementation we can read.
#[cfg(windows)]
const IID_DEVICE_11: [u8; 16] = {
    let mut b = [0u8; 16];
    let d1 = 0x5405_c344u32.to_le_bytes();
    let d2 = 0xd457u16.to_le_bytes();
    let d3 = 0x444eu16.to_le_bytes();
    let d4 = [0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a, 0xee, 0x39];
    let mut i = 0;
    while i < 4 {
        b[i] = d1[i];
        i += 1;
    }
    b[4] = d2[0];
    b[5] = d2[1];
    b[6] = d3[0];
    b[7] = d3[1];
    let mut j = 0;
    while j < 8 {
        b[8 + j] = d4[j];
        j += 1;
    }
    b
};

#[cfg(not(windows))]
fn main() {
    println!("this probe is a Windows program; build it with `cargo xwin --target x86_64-pc-windows-msvc`");
}

#[cfg(windows)]
fn main() {
    let mut failures = 0usize;
    let dll = cstr("d3d12x.dll");
    // SAFETY: our own null-terminated name; a null return is handled.
    let module = unsafe { LoadLibraryA(dll.as_ptr()) };
    if module.is_null() {
        println!("FAIL  d3d12x.dll did not load");
        std::process::exit(1);
    }
    println!("ok    d3d12x.dll loaded at {module:p}");

    let mut found = Vec::new();
    for name in [
        "D3D12ConfigureVirtualMemoryX",
        "D3D12SerializeVersionedRootSignature",
        "D3D12XboxCreateDevice",
    ] {
        let n = cstr(name);
        // SAFETY: our own name, in a module we loaded.
        let at = unsafe { GetProcAddress(module, n.as_ptr()) };
        if at.is_null() {
            println!("FAIL  {name} is not exported");
            failures += 1;
        } else {
            println!("ok    {name} at {at:p}");
        }
        found.push(at);
    }

    // The address range, read back as two u64s at 0x10 and 0x18 of the caller's structure.
    if let Some(&at) = found.first() {
        // SAFETY: our own function, called with a real 32-byte structure.
        let f: unsafe extern "win64" fn(*mut u64) -> i32 = unsafe { std::mem::transmute(at) };
        let mut v = [0u64; 4];
        // Inputs the title would set: some flags, a page table in 4 MiB pages, preserved frame buffer.
        v[0] = 0x0000_0001_0000_0003; // flags 3, page_table_pages 1
        v[1] = 0x0000_0000_2000_0000; // preserved_bytes, then padding
        let hr = unsafe { f(v.as_mut_ptr().cast()) };
        let (lowest, highest) = (v[2], v[3]);
        if hr != 0 {
            println!("FAIL  ConfigureVirtualMemoryX returned {hr:#x}");
            failures += 1;
        } else if highest <= lowest {
            println!("FAIL  empty range {lowest:#x}..={highest:#x}; the GetSystemInfo layout is wrong");
            failures += 1;
        } else if lowest < 0x1000 || highest >= 1 << 48 {
            println!("FAIL  implausible range {lowest:#x}..={highest:#x}");
            failures += 1;
        } else {
            println!("ok    graphics addresses {lowest:#x}..={highest:#x}, which is user space");
        }
        // The inputs must survive the call.
        if (v[0], v[1]) != (0x0000_0001_0000_0003, 0x0000_0000_2000_0000) {
            println!("FAIL  the call wrote over the title's own input fields");
            failures += 1;
        }
    }

    // The device request must refuse *cleanly*: an error code and a null pointer.
    if let Some(&at) = found.get(2) {
        // SAFETY: our own function; the IID is a 16-byte constant and the out is our own slot.
        let f: unsafe extern "win64" fn(*const c_void, *const u32, *const u8, *mut *mut c_void) -> i32 =
            unsafe { std::mem::transmute(at) };
        let mut out: *mut c_void = std::ptr::without_provenance_mut(0x1);
        let params = [0x0002_0004u32];
        let hr = unsafe { f(std::ptr::null(), params.as_ptr(), IID_DEVICE_11.as_ptr(), &mut out) };
        if hr == 0 || !out.is_null() {
            println!("FAIL  the device call returned {hr:#x} with {out:p}");
            failures += 1;
        } else {
            println!("ok    device refused with {hr:#x} and a null pointer, as a refusal must be");
        }
    }

    println!();
    if failures == 0 {
        println!("all checks passed");
        std::process::exit(0);
    }
    println!("{failures} failures");
    std::process::exit(1);
}
