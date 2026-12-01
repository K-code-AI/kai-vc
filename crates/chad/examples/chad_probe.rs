//! Does `chad.dll` hold its protocol when a Windows process drives it?
//!
//! ```text
//! PATH=$HOME/.cargo/bin:$PATH cargo xwin build --release --offline \
//!     --target x86_64-pc-windows-msvc -p chad --features dll --lib --examples
//! WINEPREFIX=/Data/Scarlet/foundation/.wine-probe wine \
//!     target/x86_64-pc-windows-msvc/release/examples/chad_probe.exe
//! ```
//!
//! The point is the **packed descriptor**. `StreamDesc` is `repr(C, packed)`, which means the title's
//! field-by-field writes land at odd offsets — the impulse-response pointer at byte 20, not 24. That is
//! exactly the layout mistake that compiles, loads, and then reads a pointer out of the wrong eight
//! bytes. Only a caller that builds the structure its own way can say whether we read it the same way,
//! so this file writes one by hand, byte by byte, and hands it over. The status block is read back the
//! same way, by offset, because offsets are the title's whole protocol.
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

#[cfg(not(windows))]
fn main() {
    println!("this probe is a Windows program; build it with `cargo xwin --target x86_64-pc-windows-msvc`");
}

#[cfg(windows)]
fn main() {
    let mut failures = 0usize;
    let dll = cstr("chad.dll");
    // SAFETY: our own null-terminated name; a null return is handled.
    let module = unsafe { LoadLibraryA(dll.as_ptr()) };
    if module.is_null() {
        println!("FAIL  chad.dll did not load");
        std::process::exit(1);
    }
    println!("ok    chad.dll loaded at {module:p}");

    let mut found = Vec::new();
    for name in [
        "XDspConnectWithMaximumStreamLimit",
        "XDspDeactivate",
        "XDspActivate",
        "XDspDisconnect",
        "XDspSubmitCommand",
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
    if failures > 0 {
        std::process::exit(1);
    }

    // Connect, with an arena of the title's own.
    // SAFETY: our own function, called with our own arena and slot.
    let connect: unsafe extern "win64" fn(*mut c_void, u32, u32, u32, u32, *mut *mut c_void) -> i32 =
        unsafe { std::mem::transmute(found[0]) };
    let mut arena = vec![0u8; 0x1_0000];
    let mut dsp: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { connect(arena.as_mut_ptr().cast(), 0x1_0000, 2, 4, 2, &mut dsp) };
    if hr != 0 || dsp.is_null() {
        println!("FAIL  connect returned {hr:#x} with {dsp:p}");
        std::process::exit(1);
    }
    println!("ok    connected with a 64 KiB arena");

    // A descriptor written the way the title writes one: packed, no padding, the pointer at byte 20,
    // unaligned in this buffer exactly as the layout says it is in the title's.
    let mut desc = [0u8; 28];
    desc[0..4].copy_from_slice(&1u32.to_le_bytes());
    desc[8..12].copy_from_slice(&256u32.to_le_bytes());
    desc[12..16].copy_from_slice(&2u32.to_le_bytes());
    desc[20..24].copy_from_slice(&0u32.to_le_bytes());
    let mut status: *const u32 = std::ptr::null();
    let mut stream: *mut c_void = std::ptr::without_provenance_mut(0x1);
    // SAFETY: our own functions, descriptor and slots.
    let activate: unsafe extern "win64" fn(*mut c_void, *const u8, *mut *const u32, *mut *mut c_void) -> i32 =
        unsafe { std::mem::transmute(found[2]) };
    let hr = unsafe { activate(dsp, desc.as_ptr(), &mut status, &mut stream) };
    if hr != 0 || stream.is_null() || status.is_null() {
        println!("FAIL  activate returned {hr:#x} (stream {stream:p}, status {status:p})");
        std::process::exit(1);
    }
    println!("ok    activated a 256 x 2 stream from a packed descriptor");

    // Submit a command over an output block full of noise.
    let mut out = vec![1.0f32; 256 * 2];
    let mut command = [0u8; 32];
    command[0..4].copy_from_slice(&1.0f32.to_le_bytes());
    command[4..8].copy_from_slice(&1.0f32.to_le_bytes());
    command[16..24].copy_from_slice(&(out.as_mut_ptr() as usize).to_le_bytes());
    // SAFETY: our own functions and buffers.
    let submit: unsafe extern "win64" fn(*mut c_void, *const u8, *mut u32) -> i32 =
        unsafe { std::mem::transmute(found[4]) };
    let mut ticket = 0u32;
    let hr = unsafe { submit(stream, command.as_ptr(), &mut ticket) };
    if hr != 0 {
        println!("FAIL  submit returned {hr:#x}");
        failures += 1;
    } else if !out.iter().all(|&s| s == 0.0) {
        println!("FAIL  the output block still holds its noise");
        failures += 1;
    } else {
        println!("ok    the command completed, the output is silence, ticket {ticket}");
    }

    // The status block read by offset: submitted at 0x00, completed at 0x04, result at 0x0c.
    // SAFETY: the status block belongs to the live stream and is 16 bytes.
    let (submitted, completed, result) =
        unsafe { (status.read(), status.add(1).read(), status.add(3).read() as i32) };
    if (submitted, completed, result) != (1, 1, 0) {
        println!("FAIL  status read {submitted}, {completed}, {result:#x}");
        failures += 1;
    } else {
        println!("ok    status read by offset: submitted 1, completed 1, result S_OK");
    }

    // SAFETY: our own stream and connection.
    let deactivate: unsafe extern "win64" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(found[1]) };
    let disconnect: unsafe extern "win64" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(found[3]) };
    if unsafe { deactivate(stream) } != 0 || unsafe { disconnect(dsp) } != 0 {
        println!("FAIL  teardown");
        failures += 1;
    } else {
        println!("ok    stream deactivated and connection closed");
    }

    println!();
    if failures == 0 {
        println!("all checks passed");
        std::process::exit(0);
    }
    println!("{failures} failures");
    std::process::exit(1);
}
