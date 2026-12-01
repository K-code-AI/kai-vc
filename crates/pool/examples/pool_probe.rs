//! What the kernel actually did to a pool, printed rather than assumed.
//!
//! cargo run --offline --example pool_probe

use pool::HUGE;
use pool::MapHint;
use pool::Pool;

fn dump(tag: &str, addr: usize, len: usize) {
    let maps = std::fs::read_to_string("/proc/self/smaps").unwrap_or_default();
    let mut inside = false;
    let mut printing = 0usize;
    println!("{tag}: range {addr:#x}..{:#x}", addr + len);
    for line in maps.lines() {
        if let Some(bounds) = pool::vma_bounds(line) {
            inside = bounds.0 <= addr && addr < bounds.1;
            if inside {
                println!("  vma {line}");
                printing = 12;
            }
            continue;
        }
        if inside && printing > 0 {
            printing -= 1;
            println!("  | {}", line.trim_end());
        }
    }
}

fn main() {
    println!("2 MB pages are {} bytes", HUGE);
    let mut pool = Pool::map(
        8 * HUGE,
        MapHint { at: None, force: false, huge: false, hugetlb: false },
    )
    .expect("map");
    dump("freshly mapped", pool.addr(), pool.len());
    match pool.promote() {
        Ok(()) => println!("promote: accepted"),
        Err(e) => println!("promote: refused - {e} (raw os error {:?})", e.raw_os_error()),
    }
    dump("after promote", pool.addr(), pool.len());
    match pool.populate() {
        Ok(()) => println!("populate: accepted"),
        Err(e) => println!("populate: refused - {e}"),
    }
    for off in (0..pool.len()).step_by(HUGE) {
        pool.window(off, 1).expect("window")[0] = 1;
    }
    println!(
        "kernel reports {} of {} pages of 2 MB backed as huge",
        pool.huge_bytes_in_place() / HUGE as u64,
        pool.len() / HUGE
    );
    println!("{pool:?}");
}
