//! Which of the title's imported DLLs can actually be resolved here?
//!
//! ```text
//! PATH=$HOME/.cargo/bin:$PATH cargo xwin build --release --offline \
//!     --target x86_64-pc-windows-msvc -p pe --examples
//! cd /Data/Scarlet/game   # so the search finds the DLLs the title ships
//! WINEPREFIX=... wine .../apiset.exe /tmp/imports.txt
//! ```
//!
//! A name being absent from `system32` proves nothing on its own: `api-ms-win-*` and `ext-ms-*` are API
//! **sets**, resolved by the loader to whichever DLL implements them, so there is no file to look for. The
//! only honest question is whether the loader resolves the name, and the only way to ask is to ask it.
//!
//! `DONT_RESOLVE_DLL_REFERENCES` is used deliberately. We are asking whether a name can be found, not
//! whether the DLL is willing to run: this loads no import table and calls no `DllMain`, so nothing of the
//! title's — or Wine's — code executes as a side effect of the census.
//!
//! Not the title, and it never launches it.

#[cfg(windows)]
use std::ffi::c_void;

#[cfg(windows)]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetLastError() -> u32;
}

/// Do not call `DllMain` or resolve imports: the question is whether the name exists.
#[cfg(windows)]
const DONT_RESOLVE: u32 = 0x0000_0001;

#[cfg(not(windows))]
fn main() {
    println!("this census is a Windows program; build it with `cargo xwin --target x86_64-pc-windows-msvc`");
}

#[cfg(windows)]
fn main() {
    let path = match std::env::args().nth(1) {
        Some(p) => p,
        None => {
            eprintln!("usage: apiset <file with one dll name per line>");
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
    let mut resolved = 0usize;
    let mut missing = Vec::new();
    for line in text.lines() {
        let name = line.trim();
        if name.is_empty() {
            continue;
        }
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: our own null-terminated name; a null return is handled.
        let at = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE) };
        if at.is_null() {
            // SAFETY: the failure is what we came for.
            let err = unsafe { GetLastError() };
            missing.push((name.to_string(), err));
        } else {
            resolved += 1;
        }
    }
    println!("{resolved} resolved, {} not found by the loader", missing.len());
    for (name, err) in &missing {
        println!("  {name}  err {err}");
    }
    // The exit code is the answer a script can branch on: nonzero means something has no provider.
    std::process::exit(u8::try_from(missing.len().min(200)).unwrap_or(200) as i32);
}
