//! victory.exe exports `D3D12SDKVersion` and `D3D12SDKPath` (main.rs): Windows'
//! Direct3D 12 reads them from the process's executable to load Microsoft's
//! newer runtime from `D3D12\` beside it. An executable exports nothing by
//! itself, so the linker is told to.
//!
//! Direct3D 12 reads `D3D12SDKVersion` when `d3d12.dll` is loaded. Imported the
//! usual way, it is loaded before `main` runs, so the version `main` sets from
//! the `D3D12` folder (or Windows' own, without one) came too late and every
//! start asked for 614. Loaded on its first use instead, it reads that version.
//!
//! `/EXPORT:` and `/DELAYLOAD:` are MSVC's. A GNU linker takes the same two
//! names from a module definition file, and exporting them there also keeps
//! them from `--gc-sections`; without it the executable's export directory is
//! empty, Windows never sees a version, and every start asks its own Direct3D
//! 12 for shader model 6.6 — which Windows 10's stops at 6.5, so the game is
//! refused before a frame is drawn. `d3d12.dll` is imported the usual way
//! there: loaded before `main`, it reads the 614 the static starts with, which
//! is the version the `D3D12` folder holds.
fn main() {
    match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") => {
            println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
            println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:d3d12.dll");
            println!("cargo:rustc-link-arg-bins=delayimp.lib");
        }
        _ => {
            let out = std::env::var("OUT_DIR").expect("cargo sets OUT_DIR");
            let def = std::path::Path::new(&out).join("victory-exports.def");
            std::fs::write(&def, "EXPORTS\nD3D12SDKVersion DATA\nD3D12SDKPath DATA\n")
                .expect("the .def is written into OUT_DIR");
            println!("cargo:rustc-link-arg-bins={}", def.display());
        }
    }

    // Which commit this program came from, carried in the program.
    //
    // A run's log said only `build=release`, and a minidump written by Wine carries
    // no debug records at all, so the three crash dumps on one machine could not be
    // attributed to any build: their victory.exe was 19,468,288 bytes mapped and no
    // build here was. The commit says which build a log or a dump came from, and a
    // modified tree says `-dirty` rather than claiming a commit it does not match.
    // No `git` (a source tarball, a build outside the checkout) is not an error:
    // the value is then `unknown`.
    let git = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git").args(args).output().ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let hash = git(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".to_owned());
    let dirty = git(&["status", "--porcelain"]).is_some_and(|s| !s.is_empty());
    println!(
        "cargo:rustc-env=VICTORY_BUILD={hash}{}",
        if dirty { "-dirty" } else { "" }
    );
    // So the value follows the checkout and not merely this file. Committing does
    // not touch `.git/HEAD` - it holds `ref: refs/heads/main` - so what moves is
    // the ref that HEAD points at, and that is the file to watch. When refs are
    // packed the loose file is gone and `packed-refs` is the one that changes.
    let head = std::path::Path::new("../../.git/HEAD");
    if head.exists() {
        println!("cargo:rerun-if-changed=../../.git/HEAD");
        let text = std::fs::read_to_string(head).unwrap_or_default();
        match text.trim().strip_prefix("ref: ") {
            Some(r) => {
                let r = std::path::Path::new("../../.git").join(r.trim());
                println!(
                    "cargo:rerun-if-changed={}",
                    if r.exists() {
                        r.display().to_string()
                    } else {
                        "../../.git/packed-refs".to_owned()
                    }
                );
            }
            None => println!("cargo:rerun-if-changed=../../.git/HEAD"),
        }
    }
}
