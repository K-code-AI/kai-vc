//! What the title asks of a loader, read straight out of its image.
//!
//! Run with no arguments it reads `/Data/Scarlet/game/game_scarlett_master.exe`. The output is the
//! surface: every DLL the title names, and how many functions it wants from each. Nothing here
//! needs the title running, the card, or a Wine prefix - which is the point. The reference line
//! learned its own surface by running the game and being corrected at run time; this is the same
//! list obtained before a single instruction executes, and it covers every DLL rather than only
//! the ones a graphics bug would surface.

use pe::Image;

fn names(list: &[&pe::Dll]) -> String {
    list.iter()
        .map(|d| format!("{}({})", d.name, d.count()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The API sets whose names are Xbox-only. Wine has the ordinary `core` and `crt` sets; these are
/// the ones a Linux loader cannot assume.
fn is_xbox(name: &str) -> bool {
    let low = name.to_lowercase();
    low.contains("psm-appnotify")
        || low.contains("processtopology")
        || low.contains("rtcore-ntuser")
        || low.contains("xg")
        || low.contains("xmem")
        || low.contains("xapu")
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/Data/Scarlet/game/game_scarlett_master.exe".to_string());
    let img = match Image::open(&path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("cannot read {path}: {e}");
            std::process::exit(1);
        }
    };
    print!("{}", img.summary());

    let imports = match img.imports() {
        Ok(i) => i,
        Err(e) => {
            eprintln!("the image maps but its import table does not read: {e}");
            std::process::exit(1);
        }
    };
    let mut ordered: Vec<&pe::Dll> = imports.iter().collect();
    ordered.sort_by(|a, b| b.count().cmp(&a.count()).then(a.name.cmp(&b.name)));

    let total: usize = imports.iter().map(|d| d.count()).sum();
    println!(
        "\n{} DLLs, {total} functions asked for by name or ordinal\n",
        imports.len()
    );
    for d in &ordered {
        println!("  {:<34} {:>5}", d.name, d.count());
    }

    // Who provides each module. This is the question the surface list exists to answer, and a
    // disk check alone gets it wrong: `api-ms-win-*` and `ext-ms-win-*` are API sets, resolved by
    // ntdll from a table rather than by finding a file, so their absence from system32 means
    // nothing. Sorting them out separately is what turns "54 modules missing" into the truth.
    let game = "/Data/Scarlet/game";
    let prefix = "/Data/Scarlet/prefix/drive_c/windows/system32";
    let mut ships = Vec::new();
    let mut sets = Vec::new();
    let mut owed = Vec::new();
    for d in &ordered {
        let low = d.name.to_lowercase();
        let on_disk = [game, prefix]
            .iter()
            .any(|dir| std::path::Path::new(&format!("{dir}/{}", d.name)).exists()
                || std::path::Path::new(&format!("{dir}/{low}")).exists());
        if on_disk {
            ships.push(*d);
        } else if low.starts_with("api-ms-") || low.starts_with("ext-ms-") {
            sets.push(*d);
        } else {
            owed.push(*d);
        }
    }
    println!(
        "\nshipped with the title or already in the prefix: {} modules, {} functions",
        ships.len(),
        ships.iter().map(|d| d.count()).sum::<usize>()
    );
    println!("  {}", names(&ships));
    println!(
        "\nAPI sets, resolved by ntdll rather than by a file: {} modules, {} functions",
        sets.len(),
        sets.iter().map(|d| d.count()).sum::<usize>()
    );
    println!("  the Xbox-specific ones in that group: {}", names(&sets.iter().copied().filter(|d| is_xbox(&d.name)).collect::<Vec<_>>()));
    println!(
        "\nours to provide, file and all: {} modules, {} functions",
        owed.len(),
        owed.iter().map(|d| d.count()).sum::<usize>()
    );
    for d in &owed {
        println!("  {:<28} {:>4}", d.name, d.count());
        for n in &d.names[..d.names.len().min(14)] {
            println!("      {n}");
        }
        if !d.ordinals.is_empty() {
            println!("      {} by ordinal", d.ordinals.len());
        }
    }

    // The imports that decide whether a launch gets to a picture at all. Named explicitly rather
    // than filtered by a rule, because "graphics DLL" is not a stable category across an Xbox-style
    // title: the game may bind to its own names, and a rule that quietly matches nothing reports a
    // comfortable small surface.
    println!("\nthe ones a first frame depends on:");
    for key in ["d3d12", "dxgi", "xgraphics", "xgame", "xstorage", "dwrite", "wasapi", "audio"] {
        for d in &ordered {
            if d.name.to_lowercase().contains(key) {
                println!("  {} ({} functions)", d.name, d.count());
                let shown = d.names.len().min(24);
                for n in &d.names[..shown] {
                    println!("      {n}");
                }
                if d.names.len() > shown {
                    println!("      … and {} more named, {} by ordinal", d.names.len() - shown, d.ordinals.len());
                }
            }
        }
    }
}
