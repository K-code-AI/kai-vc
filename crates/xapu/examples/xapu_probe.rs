//! Does `xapu.dll` decode for a Windows process, across the structure layouts it does not own?
//!
//! ```text
//! PATH=$HOME/.cargo/bin:$PATH cargo xwin build --release --offline \
//!     --target x86_64-pc-windows-msvc -p xapu --features dll --lib --examples
//! WINEPREFIX=/Data/Scarlet/foundation/.wine-probe wine \
//!     target/x86_64-pc-windows-msvc/release/examples/xapu_probe.exe
//! ```
//!
//! The command structures are `repr(C, packed)`, and an 80-byte result is handed back into a buffer the
//! title allocated. A layout that is wrong by four bytes does not fail to compile — it returns a frame
//! count where the pitch should be, and the title plays a wrong length of audio forever. So this file
//! builds the command and the result **byte by byte** in a separate process and checks the numbers land
//! where the console says they do.
//!
//! The offsets below are written by hand on purpose — that is the check. The first run of this probe read
//! `error` at `0x24`, which is `usec`, and reported that activation failed with error 27: twenty-seven
//! microseconds of elapsed time, and a probe bug rather than a DLL one. Both sides are now pinned: the
//! library asserts each offset, and this file writes and reads the same numbers from a separate process.
//!
//! It also decodes. Not with real speech — there is no encoder on this machine — but an all-zero Opus
//! packet is a valid 10 ms silence block, and getting 480 frames and 3,840 bytes of near-silence back
//! through the DLL is evidence the whole path works in the shipped image rather than only in the test
//! binary.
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
    let dll = cstr("xapu.dll");
    // SAFETY: our own null-terminated name; a null return is handled.
    let module = unsafe { LoadLibraryA(dll.as_ptr()) };
    if module.is_null() {
        println!("FAIL  xapu.dll did not load");
        std::process::exit(1);
    }
    println!("ok    xapu.dll loaded at {module:p}");

    let mut found = Vec::new();
    for name in [
        "XApuConnect",
        "XApuEnqueueCommand",
        "XApuDequeueResult",
        "XApuGetResultCount",
        "XApuDisconnect",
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

    // `XApuConnect(input, output, handle)`: 24 bytes in, 16 out.
    let mut input = [0u8; 24];
    input[0..4].copy_from_slice(&1u32.to_le_bytes()); // process: Opus decode
    input[4..8].copy_from_slice(&2u32.to_le_bytes()); // streams
    input[8..12].copy_from_slice(&4u32.to_le_bytes()); // commands per stream
    input[12..16].copy_from_slice(&0x1_0000u32.to_le_bytes()); // arena
    let mut output = [0u8; 16];
    let mut handle: usize = 0;
    // SAFETY: our own function and our own buffers.
    let connect: unsafe extern "win64" fn(*const u8, *mut u8, *mut usize) -> i32 =
        unsafe { std::mem::transmute(found[0]) };
    let hr = unsafe { connect(input.as_ptr(), output.as_mut_ptr(), &mut handle) };
    let arena = usize::from_le_bytes(output[0..8].try_into().unwrap());
    if hr != 0 || handle == 0 || arena == 0 {
        println!("FAIL  connect returned {hr:#x} (handle {handle:#x}, arena {arena:#x})");
        std::process::exit(1);
    }
    println!("ok    connected, arena at {arena:#x}");

    // `Activate`, written packed: the header is 24 bytes, channels at 24, and the decoder opens stereo.
    let mut activate = [0u8; 56];
    activate[0..4].copy_from_slice(&1u32.to_le_bytes()); // kind: activate
    activate[24..28].copy_from_slice(&2u32.to_le_bytes()); // channels
    // SAFETY: our own function, command and result room.
    let enqueue: unsafe extern "win64" fn(usize, *const u8, *mut u32) -> i32 =
        unsafe { std::mem::transmute(found[1]) };
    let dequeue: unsafe extern "win64" fn(usize, *mut u8) -> i32 =
        unsafe { std::mem::transmute(found[2]) };
    if unsafe { enqueue(handle, activate.as_ptr(), std::ptr::null_mut()) } != 0 {
        println!("FAIL  the activate command was refused");
        std::process::exit(1);
    }
    let mut result = [0u8; 80];
    if unsafe { dequeue(handle, result.as_mut_ptr()) } != 0 {
        println!("FAIL  no result came back");
        std::process::exit(1);
    }
    // The result echoes the header: kind at 0, stream at 4, sequence at 8. If the layout were off, these
    // would be the first things to come back wrong.
    let kind = u32::from_le_bytes(result[0..4].try_into().unwrap());
    let error = i32::from_le_bytes(result[0x2c..0x30].try_into().unwrap());
    if kind != 1 || error != 0 {
        println!("FAIL  result read kind {kind}, error {error:#x}");
        std::process::exit(1);
    }
    println!("ok    activated a stereo stream; result header and error read at their offsets");

    // Decode an all-zero packet: valid Opus, ten milliseconds of silence.
    let packet = [0u8; 32];
    let mut out = vec![1.0f32; 5760 * 2];
    let mut process = [0u8; 64];
    process[0..4].copy_from_slice(&3u32.to_le_bytes()); // kind: process
    process[0x24..0x28].copy_from_slice(&5760u32.to_le_bytes()); // frame_count
    process[0x28..0x2c].copy_from_slice(&(packet.len() as u32).to_le_bytes()); // input_length
    process[0x2c..0x34].copy_from_slice(&(packet.as_ptr() as usize).to_le_bytes()); // input
    process[0x34..0x38].copy_from_slice(&((out.len() * 4) as u32).to_le_bytes()); // output_length
    process[0x38..0x40].copy_from_slice(&(out.as_mut_ptr() as usize).to_le_bytes()); // output
    if unsafe { enqueue(handle, process.as_ptr(), std::ptr::null_mut()) } != 0 {
        println!("FAIL  the process command was refused");
        std::process::exit(1);
    }
    if unsafe { dequeue(handle, result.as_mut_ptr()) } != 0 {
        println!("FAIL  no result for the packet");
        std::process::exit(1);
    }
    let error = i32::from_le_bytes(result[0x2c..0x30].try_into().unwrap());
    let frames = u32::from_le_bytes(result[0x30..0x34].try_into().unwrap());
    let written = u32::from_le_bytes(result[0x34..0x38].try_into().unwrap());
    if error != 0 {
        println!("FAIL  the packet came back with error {error:#x}");
        failures += 1;
    } else if frames != 480 || written != 480 * 2 * 4 {
        println!("FAIL  decoded {frames} frames, {written} bytes; expected 480 and {}", 480 * 2 * 4);
        failures += 1;
    } else if !out[..960].iter().all(|&s| s.abs() < 0.01) || !out[960..].iter().all(|&s| s == 1.0) {
        println!("FAIL  the samples are not what a silent packet should give");
        failures += 1;
    } else {
        println!("ok    decoded 480 frames, 3840 bytes of silence, nothing written past the count");
    }

    // A packet that is not Opus is refused rather than answered with something.
    let junk = [0xFFu8; 32];
    process[0x2c..0x34].copy_from_slice(&(junk.as_ptr() as usize).to_le_bytes());
    if unsafe { enqueue(handle, process.as_ptr(), std::ptr::null_mut()) } != 0 {
        println!("FAIL  the junk command was refused at the call");
        failures += 1;
    } else {
        if unsafe { dequeue(handle, result.as_mut_ptr()) } != 0 {
            println!("FAIL  no result for the junk packet");
            failures += 1;
        }
        let error = i32::from_le_bytes(result[0x2c..0x30].try_into().unwrap());
        let frames = u32::from_le_bytes(result[0x30..0x34].try_into().unwrap());
        if error == 0 || frames != 0 {
            println!("FAIL  junk came back with error {error:#x} and {frames} frames");
            failures += 1;
        } else {
            println!("ok    a packet that is not Opus is refused with {error:#x} and no frames claimed");
        }
    }

    // SAFETY: our own connection.
    let disconnect: unsafe extern "win64" fn(usize) -> i32 =
        unsafe { std::mem::transmute(found[4]) };
    if unsafe { disconnect(handle) } != 0 {
        println!("FAIL  disconnect");
        failures += 1;
    } else {
        println!("ok    connection closed");
    }

    println!();
    if failures == 0 {
        println!("all checks passed");
        std::process::exit(0);
    }
    println!("{failures} failures");
    std::process::exit(1);
}
