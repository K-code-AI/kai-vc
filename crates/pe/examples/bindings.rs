//! Can every function the title binds actually be found where it will be looked for?
//!
//! On Linux, dump the bindings:
//!
//! ```text
//! cargo run --offline -q -p pe --example bindings -- /Data/Scarlet/game/game_scarlett_master.exe > /tmp/bindings.txt
//! ```
//!
//! Under Wine, resolve them:
//!
//! ```text
//! PATH=$HOME/.cargo/bin:$PATH cargo xwin build --release --offline \
//!     --target x86_64-pc-windows-msvc -p pe --examples
//! cd /Data/Scarlet/game
//! WINEPREFIX=... wine .../bindings.exe /tmp/bindings.txt
//! ```
//!
//! A DLL resolving by name is only half the question. The loader also has to find every **function** the
//! title asks for inside it, and a missing one fails the load with error 127 before `main` runs — the
//! least informative kind of failure there is, and exactly what a first launch would otherwise discover.
//!
//! `GetProcAddress` reads a module's export table, which is available even when the module was loaded with
//! `DONT_RESOLVE_DLL_REFERENCES`, so this answers the whole question without calling a single `DllMain`.
//! Nothing of the title's code runs, and nothing of Wine's.
//!
//! Not the title, and it never launches it.

#[cfg(windows)]
use std::collections::HashMap;
#[cfg(windows)]
use core::ffi::c_void;

#[cfg(windows)]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
}

/// Do not call `DllMain` or resolve imports; the export table is enough for this.
#[cfg(windows)]
const DONT_RESOLVE: u32 = 0x0000_0001;

/// The dump side: one `dll<TAB>name` or `dll<TAB>#ordinal` per line.
#[cfg(not(windows))]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: bindings <title.exe>");
        std::process::exit(2);
    };
    let image = match pe::Image::open(path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("cannot read {path}: {e}");
            std::process::exit(1);
        }
    };
    match image.imports() {
        Ok(dlls) => {
            for dll in dlls {
                for name in dll.names {
                    println!("{}\t{name}", dll.name);
                }
                for ordinal in dll.ordinals {
                    println!("{}\t#{ordinal}", dll.name);
                }
            }
        }
        Err(e) => {
            eprintln!("cannot read the import directory: {e}");
            std::process::exit(1);
        }
    }
}

/// The resolve side.
#[cfg(windows)]
fn main() {
    let path = match std::env::args().nth(1) {
        Some(p) => p,
        None => {
            eprintln!("usage: bindings <file of dll<TAB>binding lines>");
            std::process::exit(2);
        }
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot read {path}: {e}");
            std::process::exit(1);
        }
    };
    let mut modules: HashMap<String, *mut c_void> = HashMap::new();
    let mut found = 0usize;
    let mut no_dll = 0usize;
    let mut gone: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let Some((dll, what)) = line.split_once('\t') else { continue };
        let dll = dll.trim();
        let what = what.trim();
        if dll.is_empty() || what.is_empty() {
            continue;
        }
        let at = match modules.get(dll) {
            Some(&m) => m,
            None => {
                let wide: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
                // SAFETY: our own null-terminated name; a null return is recorded and reused as null.
                let m = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE) };
                modules.insert(dll.to_string(), m);
                m
            }
        };
        if at.is_null() {
            no_dll += 1;
            continue;
        }
        // An ordinal is passed as a number in the pointer, the way Win32 does it.
        let proc = if let Some(n) = what.strip_prefix('#') {
            let Ok(number) = n.parse::<usize>() else { continue };
            // SAFETY: reading the export table of a module we loaded.
            unsafe { GetProcAddress(at, number as *const i8) }
        } else {
            let c: Vec<i8> = what.bytes().map(|b| b as i8).chain(std::iter::once(0)).collect();
            // SAFETY: as above, with a null-terminated name.
            unsafe { GetProcAddress(at, c.as_ptr()) }
        };
        if proc.is_null() {
            gone.push((dll.to_string(), what.to_string()));
        } else {
            found += 1;
        }
    }
    println!(
        "{found} bindings resolved, {} not found in a DLL that was, {} behind a DLL that is not there",
        gone.len(),
        no_dll
    );
    let mut last = "";
    for (dll, what) in &gone {
        if dll != last {
            println!("  {dll}");
            last = dll;
        }
        println!("      {what}");
    }
    std::process::exit(u8::try_from((gone.len() + no_dll).min(200)).unwrap_or(200) as i32);
}
