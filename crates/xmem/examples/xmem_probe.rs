//! Does the DLL actually work, as Windows sees it?
//!
//! Built for the Windows target and run under Wine:
//!
//! ```text
//! PATH=$HOME/.cargo/bin:$PATH cargo xwin build --release --offline \
//!     --target x86_64-pc-windows-msvc -p xmem --features dll --example xmem_probe
//! wine target/x86_64-pc-windows-msvc/release/examples/xmem_probe.exe
//! ```
//!
//! It loads `xmem.dll` the way a title would, resolves all twelve names, and then uses three of them
//! for something that cannot be faked: it asks for memory, writes through the address returned, and
//! reads it back. An export table can list a name that resolves to a stub; only a write that survives
//! proves there is memory behind it.
//!
//! This is not the title and never launches it. It is the smallest thing that separates "the DLL
//! loads" from "the DLL loads and does the job".

// Windows only. Gating the whole crate with `#![cfg(windows)]` was the first attempt and it does not
// work: an example with no `main` is a compile error on the target that skipped it, so each item is
// gated and Linux gets a `main` that says what happened instead of nothing at all.

#[cfg(windows)]
use std::ffi::c_void;

#[cfg(windows)]
unsafe extern "system" {
    fn LoadLibraryA(name: *const i8) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
}

#[cfg(windows)]
const NAMES: [&str; 13] = [
    "XMemAlloc",
    "XMemAllocDefault",
    "XMemAllocatePhysicalPages",
    "XMemVirtualQuery",
    "XMemFree",
    "XMemFreeDefault",
    "XMemFreePhysicalPages",
    "XMemGetWorkingSetStatistics",
    "XMemIsToolsMemAvailable",
    "XMemMapPhysicalPages",
    "XMemMapPhysicalPagesScatter",
    "XMemTransferMemory",
    "XMemVirtualAlloc",
];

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

    let dll = cstr("xmem.dll");
    // SAFETY: a null-terminated name we just built; a null return is handled.
    let module = unsafe { LoadLibraryA(dll.as_ptr()) };
    if module.is_null() {
        println!("FAIL  xmem.dll did not load");
        std::process::exit(1);
    }
    println!("ok    xmem.dll loaded at {module:p}");

    let mut resolved = Vec::with_capacity(NAMES.len());
    for name in NAMES {
        let n = cstr(name);
        // SAFETY: our own null-terminated name, in a module we just loaded.
        let at = unsafe { GetProcAddress(module, n.as_ptr()) };
        if at.is_null() {
            println!("FAIL  {name} is not exported");
            failures += 1;
        } else {
            println!("ok    {name} at {at:p}");
        }
        resolved.push((name, at));
    }

    // The working set, read as the raw words the title reads. Eighty bytes, in the order
    // `layout_matches_what_the_title_reads` pins on the Linux side.
    let mut words = [0u64; 10];
    if let Some((_, at)) = resolved.iter().find(|(n, _)| *n == "XMemGetWorkingSetStatistics") {
        // SAFETY: our own buffer; the export checks the pointer regardless.
        let f: unsafe extern "win64" fn(u32, *mut u64) -> i32 = unsafe { std::mem::transmute(*at) };
        let ok = unsafe { f(0, words.as_mut_ptr()) };
        if ok != 1 {
            println!("FAIL  XMemGetWorkingSetStatistics said {ok}; a state should be installed by DllMain");
            failures += 1;
        } else {
            let (limit, used) = (words[0], words[1]);
            println!(
                "ok    working set: title limit {} MB, used {} MB, card tier limit {} MB",
                limit >> 20,
                used >> 20,
                words[5] >> 20
            );
            if limit == 0 {
                println!("FAIL  the title would be told it has no memory at all");
                failures += 1;
            }
        }
    }

    // Tools memory must read as unavailable, or the title takes a development-kit path we do not have.
    if let Some((_, at)) = resolved.iter().find(|(n, _)| *n == "XMemIsToolsMemAvailable") {
        // SAFETY: our own function, no arguments, no memory touched.
        let f: unsafe extern "win64" fn() -> i32 = unsafe { std::mem::transmute(*at) };
        let got = unsafe { f() };
        if got != 0 {
            println!("FAIL  XMemIsToolsMemAvailable said {got}, expected 0 on a retail console");
            failures += 1;
        } else {
            println!("ok    no tools memory, as a retail console reports");
        }
    }

    // The one that cannot be faked: ask for memory, write through it, read it back.
    let two_mb = 2usize << 20;
    if let Some(((_, alloc), (_, free))) = resolved
        .iter()
        .find(|(n, _)| *n == "XMemAllocDefault")
        .zip(resolved.iter().find(|(n, _)| *n == "XMemFreeDefault"))
    {
        // SAFETY: our own functions, called with the signature the title uses.
        let alloc: unsafe extern "win64" fn(usize, u64) -> *mut c_void =
            unsafe { std::mem::transmute(*alloc) };
        let free: unsafe extern "win64" fn(*mut c_void, u64) = unsafe { std::mem::transmute(*free) };
        let p = unsafe { alloc(two_mb, 0) };
        if p.is_null() {
            println!("FAIL  XMemAllocDefault returned null for 2 MB");
            failures += 1;
        } else {
            let at = p as usize;
            println!("ok    XMemAllocDefault gave {at:#x}");
            if at % two_mb != 0 {
                println!("FAIL  that address is not 2 MB aligned; write watches would run at 4 KB");
                failures += 1;
            }
            // SAFETY: the allocation is 2 MB, so offset 0 and the last byte are both inside it.
            unsafe {
                p.cast::<u8>().write(0x5A);
                std::ptr::write(p.cast::<u8>().add(two_mb - 1), 0xA5);
            }
            let first = unsafe { p.cast::<u8>().read() };
            let last = unsafe { p.cast::<u8>().add(two_mb - 1).read() };
            if first != 0x5A || last != 0xA5 {
                println!("FAIL  wrote through it and it did not hold ({first:#02x}, {last:#02x})");
                failures += 1;
            } else {
                println!("ok    both ends of the 2 MB hold what was written");
            }
            unsafe { free(p, 0) };
            println!("ok    given back");
        }
    }

    // `XMemVirtualQuery`, which the title's BVH builder is the only caller of. Read as nine words,
    // because the structure is 48 bytes of host information plus a flags word, a tag code and a
    // 4-byte tag — 64 bytes, eight words. A field at the wrong offset is the failure mode here: the
    // first version of this struct said 56 and every assertion in the crate agreed with itself.
    match resolved.iter().find(|(n, _)| *n == "XMemVirtualQuery") {
        None => {
            println!("FAIL  XMemVirtualQuery was not resolved above");
            failures += 1;
        }
        Some((_, at)) => {
            // SAFETY: our own function, called with the signature the title uses.
            let query: unsafe extern "win64" fn(*mut c_void, *const c_void, *mut u64) -> i32 =
                unsafe { std::mem::transmute(*at) };
            let current = -1isize as *mut c_void; // the pseudo handle for this process
            let mut words = [0u64; 8];
            let here = &words as *const [u64; 8] as *const c_void;
            // SAFETY: our own function, our own buffer, our own process.
            let answered = unsafe { query(current, here, words.as_mut_ptr()) };
            let state = (words[4] & 0xffff_ffff) as u32;
            if answered != 1 {
                println!("FAIL  XMemVirtualQuery refused an address the process is standing on");
                failures += 1;
            } else if state & 0x1000 == 0 {
                println!("FAIL  it did not report the stack as committed (state {state:#x})");
                failures += 1;
            } else if words[6] != 3 {
                println!("FAIL  a committed page reported flags {}, not graphics (3)", words[6]);
                failures += 1;
            } else {
                println!(
                    "ok    XMemVirtualQuery relayed the host and called the page graphics memory"
                );
            }
            // An address nobody owns must not hand back a run length to use. What the host says is
            // printed either way: this is the one query the BVH builder makes in anger, so its
            // answer for a hole is worth having on record.
            let mut hole = [7u64; 8];
            // SAFETY: as above; the address is deliberately not ours and is never dereferenced.
            let answered =
                unsafe { query(current, 0x0000_0001_0000 as *const c_void, hole.as_mut_ptr()) };
            println!(
                "note  an address nobody owns answered {answered} with region size {:#x}",
                hole[3]
            );
        }
    }

    println!();
    if failures == 0 {
        println!("all {} checks passed", NAMES.len() + 4);
        std::process::exit(0);
    }
    println!("{failures} failures");
    std::process::exit(1);
}
