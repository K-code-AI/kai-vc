//! Can a foreign Windows caller drive one of our COM objects through its table?
//!
//! ```text
//! PATH=$HOME/.cargo/bin:$PATH cargo xwin build --release --offline \
//!     --target x86_64-pc-windows-msvc -p com --features dll --lib --examples
//! WINEPREFIX=/Data/Scarlet/foundation/.wine-probe wine \
//!     target/x86_64-pc-windows-msvc/release/examples/com_probe.exe
//! ```
//!
//! This is the mechanism every call in the layer goes through once the device exists: the title gets an
//! object pointer, reads its first word as a table address, reads a slot, and calls it. Nothing about
//! that is checked by our own tests, because our tests call the Rust function directly and the title
//! never will — it goes through memory. So the probe does it the title's way, from a separate process,
//! through the loaded image.
//!
//! The library is called `kaicom` rather than `com` on purpose: Windows and Wine both have their own
//! `com.dll`, and a name that shadows a system component is a mystery waiting for someone else.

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
    let dll = cstr("kaicom.dll");
    // SAFETY: our own null-terminated name; a null return is handled.
    let module = unsafe { LoadLibraryA(dll.as_ptr()) };
    if module.is_null() {
        println!("FAIL  kaicom.dll did not load");
        std::process::exit(1);
    }
    let create_name = cstr("ComProbeCreate");
    // SAFETY: our own name, in a module we loaded.
    let create = unsafe { GetProcAddress(module, create_name.as_ptr()) };
    if create.is_null() {
        println!("FAIL  ComProbeCreate is not exported");
        std::process::exit(1);
    }
    println!("ok    kaicom.dll loaded, ComProbeCreate at {create:p}");

    // Get an object, the way any creation call hands one out.
    // SAFETY: our own function, called with our own slot.
    let create: unsafe extern "win64" fn(*mut *const c_void) -> i32 =
        unsafe { std::mem::transmute(create) };
    let mut object: *const c_void = std::ptr::null_mut();
    if unsafe { create(&mut object) } != 0 || object.is_null() {
        println!("FAIL  no object came back");
        std::process::exit(1);
    }
    println!("ok    object at {object:p}");

    // The first word of the object is its table; the slots are COM's, in COM's order.
    // SAFETY: the object is 16 bytes of header that the DLL guarantees, and the table follows it.
    let table = unsafe { *(object as *const *const *const c_void) };
    if table.is_null() {
        println!("FAIL  the object's first word is not a table");
        std::process::exit(1);
    }
    // SAFETY: a three-slot table the DLL owns.
    let (query, add_ref, release) =
        unsafe { (table.read(), table.add(1).read(), table.add(2).read()) };

    // SAFETY: the slots are the DLL's own functions, called with the signatures COM promises.
    let add_ref: unsafe extern "win64" fn(*const c_void) -> u32 = unsafe { std::mem::transmute(add_ref) };
    let release: unsafe extern "win64" fn(*const c_void) -> u32 = unsafe { std::mem::transmute(release) };
    let query: unsafe extern "win64" fn(*const c_void, *const u8, *mut *const c_void) -> i32 =
        unsafe { std::mem::transmute(query) };

    // References, counted the way the title counts them.
    let up = unsafe { add_ref(object) };
    if up != 2 {
        println!("FAIL  AddRef returned {up}, expected 2");
        failures += 1;
    } else {
        println!("ok    AddRef through the table returned 2");
    }

    // `IUnknown` must be answered for, with the same pointer — a different one is a different object,
    // which is legal in COM and a bug here, because our objects are their own identity.
    let mut same: *const c_void = std::ptr::without_provenance_mut(0x1);
    let hr = unsafe { query(object, kaicom::IID_UNKNOWN.as_ptr(), &mut same) };
    if hr != 0 || same != object {
        println!("FAIL  QueryInterface(IUnknown) -> {hr:#x} with {same:p}, expected the same pointer");
        failures += 1;
    } else {
        println!("ok    QueryInterface(IUnknown) answered with the same object");
    }

    // And something we do not implement must be refused with a null pointer, not a plausible one.
    let mut none: *const c_void = std::ptr::without_provenance_mut(0x2);
    let hr = unsafe { query(object, kaicom::IID_NOTHING.as_ptr(), &mut none) };
    if hr != kaicom::E_NOINTERFACE || !none.is_null() {
        println!("FAIL  an unknown interface returned {hr:#x} with {none:p}");
        failures += 1;
    } else {
        println!("ok    an unknown interface was refused with a null pointer");
    }

    // The counts are deterministic, so they are asserted rather than admired: one from the creation
    // call, one from the successful query, two releases back down, and the object still there to be
    // added to afterwards because it is permanent.
    let one = unsafe { release(object) };
    let two = unsafe { release(object) };
    let three = unsafe { add_ref(object) };
    if (one, two, three) != (2, 1, 2) {
        println!("FAIL  counts went {one}, {two}, {three}; expected 2, 1, 2");
        failures += 1;
    } else {
        println!("ok    released twice to 1, and still alive to be referenced again");
    }

    // A release past zero must stop at zero and must not free a process-lifetime object.
    let mut extra = 0u32;
    for _ in 0..4 {
        extra = unsafe { release(object) };
    }
    let alive = unsafe { add_ref(object) };
    if extra != 0 || alive != 1 {
        println!("FAIL  after over-release the count read {extra}, then {alive}");
        failures += 1;
    } else {
        println!("ok    four releases too many stopped at zero and freed nothing");
    }

    println!();
    if failures == 0 {
        println!("all checks passed: a foreign caller drove the table end to end");
        std::process::exit(0);
    }
    println!("{failures} failures");
    std::process::exit(1);
}
