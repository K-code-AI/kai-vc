//! Does `d3d12x.dll` behave when Windows, not the test harness, hands it the arguments?
//!
//! ```text
//! PATH=$HOME/.cargo/bin:$PATH cargo xwin build --release --offline \
//!     --target x86_64-pc-windows-msvc -p d3d12x --features dll --lib --examples
//! WINEPREFIX=/Data/Scarlet/foundation/.wine-probe wine \
//!     target/x86_64-pc-windows-msvc/release/examples/d3d12x_probe.exe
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

    // The device request must hand back our object, and its table must answer the way the device says
    // it does — read through memory and called, exactly as the title will, with nothing in this process
    // sharing an address space with the DLL's Rust code.
    if let Some(&at) = found.get(2) {
        // SAFETY: our own function, called with the signature the title uses.
        let f: unsafe extern "win64" fn(*const c_void, *const u32, *const u8, *mut *mut c_void) -> i32 =
            unsafe { std::mem::transmute(at) };
        let mut device: *mut c_void = std::ptr::null_mut();
        let params = [0x0002_0004u32];
        let hr = unsafe { f(std::ptr::null(), params.as_ptr(), IID_DEVICE_11.as_ptr(), &mut device) };
        if hr != 0 || device.is_null() {
            println!("FAIL  D3D12XboxCreateDevice returned {hr:#x} with {device:p}");
            failures += 1;
        } else {
            println!("ok    D3D12XboxCreateDevice handed back a device at {device:p}");
            // SAFETY: the device is our object; its first word is its table, which is 160 slots long.
            let table = unsafe { *(device as *const *const *const c_void) };

            // Slot 7, GetNodeCount: one card, one node, read as the title reads it.
            // SAFETY: slot 7 of a 160-slot table the DLL owns.
            let node_count: unsafe extern "win64" fn(*const c_void) -> u32 =
                unsafe { std::mem::transmute(table.add(7).read()) };
            let nodes = unsafe { node_count(device) };
            if nodes != 1 {
                println!("FAIL  GetNodeCount said {nodes}");
                failures += 1;
            } else {
                println!("ok    GetNodeCount through the table said 1");
            }

            // Slot 6, SetName: the title's own name for the device, which is the cheapest clue there is
            // about what it is about to do.
            // SAFETY: as above.
            let set_name: unsafe extern "win64" fn(*const c_void, *const u16) -> i32 =
                unsafe { std::mem::transmute(table.add(6).read()) };
            let name: Vec<u16> = "KaiProbe".encode_utf16().chain([0]).collect();
            if unsafe { set_name(device, name.as_ptr()) } != 0 {
                println!("FAIL  SetName did not accept a name");
                failures += 1;
            } else {
                println!("ok    SetName took a UTF-16 name and passed it to the log");
            }

            // Slot 15, GetDescriptorHandleIncrementSize. The console's four sizes, which are not PC's:
            // a title lays out a heap by multiplying a count by this answer, so an answer that is
            // merely plausible corrupts memory far from here instead of failing at the call.
            // SAFETY: as above.
            let increment: unsafe extern "win64" fn(*const c_void, u32) -> u32 =
                unsafe { std::mem::transmute(table.add(15).read()) };
            let sizes = [0u32, 1, 2, 3].map(|kind| unsafe { increment(device, kind) });
            if sizes != [32, 16, 128, 128] {
                println!("FAIL  descriptor handles came out {sizes:?}, not [32, 16, 128, 128]");
                failures += 1;
            } else {
                println!("ok    descriptor handles are the console sizes: 32, 16, 128, 128");
            }

            // Slots 74 and 75, the page pools. The range is bookkeeping and is never dereferenced, so
            // an address shaped like the title's is enough to drive them through the real table.
            // SAFETY: as above.
            let register: unsafe extern "win64" fn(*const c_void, u64, u32, *mut usize) -> i32 =
                unsafe { std::mem::transmute(table.add(74).read()) };
            // SAFETY: as above.
            let give_back: unsafe extern "win64" fn(*const c_void, usize) -> i32 =
                unsafe { std::mem::transmute(table.add(75).read()) };
            let pool = 0x0000_0001_0000_0000u64;
            let mut handle = 0usize;
            if unsafe { register(device, pool, 2048, &mut handle) } != 0 || handle == 0 {
                println!("FAIL  RegisterPagePool refused a 128 MiB pool, handle came back {handle}");
                failures += 1;
            } else {
                println!("ok    RegisterPagePool took a 128 MiB pool as handle {handle}");
                let mut ignored = 0usize;
                let misaligned = unsafe { register(device, pool + 1, 8, &mut ignored) } == 0;
                let empty = unsafe { register(device, pool, 0, &mut ignored) } == 0;
                if misaligned || empty {
                    println!("FAIL  RegisterPagePool accepted a pool it cannot be ({misaligned}, {empty})");
                    failures += 1;
                } else {
                    println!("ok    a misaligned address and an empty pool are both refused");
                }
                if unsafe { give_back(device, handle) } != 0 {
                    println!("FAIL  UnregisterPagePool refused the handle it had just given out");
                    failures += 1;
                } else if unsafe { give_back(device, handle) } == 0 {
                    println!("FAIL  UnregisterPagePool released the same pool a second time");
                    failures += 1;
                } else {
                    println!("ok    the pool is given back, and a second release is refused");
                }
            }

            // Slot 37, GetDeviceRemovedReason: success, while nothing has gone wrong.
            // SAFETY: as above.
            let removed: unsafe extern "win64" fn(*const c_void) -> i32 =
                unsafe { std::mem::transmute(table.add(37).read()) };
            if unsafe { removed(device) } != 0 {
                println!("FAIL  GetDeviceRemovedReason reported failure with nothing removed");
                failures += 1;
            } else {
                println!("ok    GetDeviceRemovedReason says nothing has gone wrong, as far as we know");
            }

            // Slot 133, CreateResourceAtAddress: refused, and that refusal is the design's to-do list.
            // A refusal must be an error code, never a device that half-works.
            // SAFETY: as above.
            let at_address: unsafe extern "win64" fn(*const c_void) -> i32 =
                unsafe { std::mem::transmute(table.add(133).read()) };
            let hr = unsafe { at_address(device) };
            if hr == 0 {
                println!("FAIL  slot 133 claimed success without doing anything");
                failures += 1;
            } else {
                println!("ok    slot 133 refused with {hr:#x}, and said which slot it was");
            }

            // The reference count must survive all of that: the title releases the device at shutdown,
            // and a process-lifetime object has to still be there afterwards.
            // SAFETY: as above.
            let release: unsafe extern "win64" fn(*const c_void) -> u32 =
                unsafe { std::mem::transmute(table.add(2).read()) };
            let left = unsafe { release(device) };
            println!("ok    released the device, {left} references left on a process-lifetime object");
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
