//! Does a DLL we built export exactly what the title asks that DLL for?
//!
//! ```text
//! cargo run -p pe --example exports -- \
//!     target/x86_64-pc-windows-msvc/release/xmem.dll \
//!     /Data/Scarlet/game/game_scarlett_master.exe xmem.dll
//! ```
//!
//! The first file is our DLL, the second the title, and the third the name the title calls the DLL
//! by - which is what its import table is keyed on, and need not match the file's name on disk.
//!
//! With only the first argument it lists the exports and nothing else.
//!
//! This is the check that replaces hoping. Building a Windows DLL and building one the title will
//! bind to are different achievements: the linker spells a function however the source spells it,
//! the title binds by the bytes in its import table, and a single character of difference is a
//! loader that says "the procedure entry point X could not be located" at the worst possible moment.

use pe::Image;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(ours) = args.first() else {
        eprintln!("usage: exports <our.dll> [title.exe [dll-name-as-the-title-calls-it]]");
        return ExitCode::from(2);
    };
    let ours = match Image::open(ours) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("cannot read {ours}: {e}");
            return ExitCode::from(1);
        }
    };
    let exports = match ours.exports() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("cannot read its export table: {e}");
            return ExitCode::from(1);
        }
    };
    println!(
        "{} exports from {}",
        exports.len(),
        ours.summary()
            .lines()
            .next()
            .unwrap_or("the file")
    );
    for e in &exports {
        let forward = if e.forwarded {
            " (forwarded, not implemented here)"
        } else {
            ""
        };
        println!("  {:<34} ordinal {:<6}{forward}", e.name, e.ordinal);
    }

    // Without the title there is nothing to compare against, and a list is still worth having.
    let (Some(title), Some(wanted_by)) = (args.get(1), args.get(2)) else {
        println!("(no title given, so nothing was compared)");
        return ExitCode::SUCCESS;
    };
    let title = match Image::open(title) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("cannot read {title}: {e}");
            return ExitCode::from(1);
        }
    };
    let imports = match title.imports() {
        Ok(i) => i,
        Err(e) => {
            eprintln!("cannot read the title's imports: {e}");
            return ExitCode::from(1);
        }
    };
    let Some(dll) = imports.iter().find(|d| d.name.eq_ignore_ascii_case(wanted_by)) else {
        eprintln!("the title does not import {wanted_by} at all");
        return ExitCode::from(1);
    };

    let have: Vec<&str> = exports.iter().map(|e| e.name.as_str()).collect();
    let missing: Vec<&str> = dll
        .names
        .iter()
        .map(|s| s.as_str())
        .filter(|n| !have.contains(n))
        .collect();
    let extra: Vec<&str> = have
        .iter()
        .copied()
        .filter(|n| !dll.names.iter().any(|w| w.as_str() == *n))
        .collect();

    println!("\nthe title asks {wanted_by} for {} functions", dll.names.len());
    println!("we export {}", have.len());
    if missing.is_empty() && extra.is_empty() {
        println!("exact match: every name the title binds to is here, and nothing else is");
        return ExitCode::SUCCESS;
    }
    if !missing.is_empty() {
        println!("\nMISSING - the title would fail to start on these:");
        for m in &missing {
            println!("  {m}");
        }
    }
    if !extra.is_empty() {
        println!("\nEXTRA - exported but never asked for, harmless until it is a typo:");
        for e in &extra {
            println!("  {e}");
        }
    }
    ExitCode::from(1)
}
