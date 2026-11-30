//! Whether the pool gets 2 MB pages, and what has to happen for that.
//!
//!     cargo run --release --example huge -p pool
//!
//! `docs/uma.md` records that re-arming a watched range costs about 25 ns a page when the range is
//! backed by 2 MB pages and about 9,900 ns a page when it is not - a 400x difference, which makes
//! huge backing a precondition rather than a preference. That figure came from a pool that reported
//! 1,058 of 2,048 MB huge, and while chasing it two things turned up: this machine runs transparent
//! huge pages in `[madvise]` mode, so a page becomes huge only where someone asks; and nothing in
//! this repo asked. Not the host layer, not any example.
//!
//! So this asks in the orders that matter and reads the kernel's answer, which is `AnonHugePages` in
//! `/proc/self/smaps` - not our own guess. Each case maps its own pool and lets go of it before the
//! next, because the interesting variable is the order of the calls, not the memory left over from
//! the previous case.

use pool::{MapHint, Pool};

const HUGE: usize = 2 << 20;
const PAGES: usize = 256;
const BIG: usize = 1024;

fn main() {
    let mode = std::fs::read_to_string("/sys/kernel/mm/transparent_hugepage/enabled")
        .unwrap_or_default()
        .replace('\n', "");
    println!("transparent huge pages: {mode}");
    println!("free memory: {}", free_line());
    println!();
    println!("  {:<38} {:>9} {:>9}", "what was done", "MB huge", "share");

    // The 512 MB cases answer "does asking work". The 2 GB case answers the question that actually
    // matters, because this is the size the title's pool is near and the size at which the re-arm
    // curve fell off a cliff: can the machine give 2 MB pages all the way up, with a hundred
    // gigabytes of something else already resident?
    for (label, order) in [
        ("mapped and asked, but no pages yet", Order::Nothing),
        ("MADV_HUGEPAGE, then MADV_POPULATE_WRITE", Order::AskThenPopulate),
        ("MADV_POPULATE_WRITE, then MADV_HUGEPAGE", Order::PopulateThenAsk),
        ("MADV_HUGEPAGE, then touched by hand", Order::AskThenTouch),
        ("2 GB: MADV_HUGEPAGE then populate", Order::Big),
        ("2 GB: populated in 512 MB chunks", Order::Chunked2),
        ("4 GB: populated in 512 MB chunks", Order::Chunked4),
    ] {
        let pages = match order {
            Order::Big | Order::Chunked2 => BIG,
            Order::Chunked4 => 2 * BIG,
            _ => PAGES,
        };
        let pool = Pool::map(pages * HUGE, MapHint::default()).expect("map");
        match order {
            Order::Big => { let _ = pool.populate(); }
            // The same total, filled in pieces, to tell "this mapping is too big for the kernel to
            // promote at all" from "the machine has run out of 2 MB-contiguous memory". The first
            // says chunk the pool; the second says live with partial backing and never re-arm a
            // range we have not consumed.
            Order::Chunked2 | Order::Chunked4 => {
                for offset in (0..pool.len()).step_by(PAGES * HUGE) {
                    let part = (pool.len() - offset).min(PAGES * HUGE);
                    let at = (pool.addr() + offset) as *mut libc::c_void;
                    unsafe {
                        libc::madvise(at, part, libc::MADV_HUGEPAGE);
                        libc::madvise(at, part, 23 /* MADV_POPULATE_WRITE */);
                    }
                    println!("    {} MB filled so far: {} MB huge",
                        (offset + part) / (1 << 20), pool.huge_bytes_in_place() / (1 << 20));
                }
            }
            Order::Nothing => {}
            Order::AskThenPopulate => {
                pool.request_huge();
                let _ = pool.populate();
            }
            Order::PopulateThenAsk => {
                let _ = pool.populate();
                pool.request_huge();
            }
            Order::AskThenTouch => {
                pool.request_huge();
                for offset in (0..pool.len()).step_by(HUGE) {
                    unsafe { std::ptr::write_volatile((pool.addr() + offset) as *mut u8, 1u8) };
                }
            }
        }
        let huge = pool.huge_bytes_in_place() / (1 << 20);
        println!("  {:<38} {:>9} {:>8.0}%", label, huge,
            huge as f64 * 100.0 / (pages * HUGE / (1 << 20)) as f64);
    }

    per_mapping_or_global();
}

enum Order {
    Big,
    Chunked2,
    Chunked4,
    Nothing,
    AskThenPopulate,
    PopulateThenAsk,
    AskThenTouch,
}

/// MemAvailable, because a machine holding a hundred gigabytes of someone else's working set is not
/// the machine that decides whether a 2 MB allocation succeeds.
fn free_line() -> String {
    for line in std::fs::read_to_string("/proc/meminfo").unwrap_or_default().lines() {
        if line.starts_with("MemAvailable:") {
            let kb: u64 = line.split_whitespace().nth(1).unwrap_or("0").parse().unwrap_or(0);
            return format!("{} MB", kb / 1024);
        }
    }
    "unknown".to_string()
}

/// Whether the stall is per mapping or global, which is the difference between "build the pool in
/// segments" and "nothing we do in userspace will help". A second pool is mapped and filled while a
/// 2 GB one that stalled is still alive: if the newcomer reaches 100 percent, the limit belongs to
/// the mapping and the pool should be a list of segments; if it reaches none, the machine is simply
/// out of 2 MB-contiguous memory and the honest answer is to stop promising huge pages and price the
/// 4 KB case instead.
fn per_mapping_or_global() {
    let big = Pool::map(BIG * HUGE, MapHint::default()).expect("map big");
    let _ = big.populate();
    let big_huge = big.huge_bytes_in_place() / (1 << 20);
    let small = Pool::map(PAGES * HUGE, MapHint::default()).expect("map small");
    let _ = small.populate();
    let small_huge = small.huge_bytes_in_place() / (1 << 20);
    println!();
    println!("  while a {} MB pool holds {} MB huge, a fresh {} MB pool gets {} MB huge",
        BIG * HUGE / (1 << 20), big_huge, PAGES * HUGE / (1 << 20), small_huge);
    // Not a panic: the whole point of the line is to be readable in a log where it fails, and it
    // fails on this machine routinely because whatever is measuring is itself holding a hundred
    // gigabytes, which is what exhausts the contiguous supply.
    if small_huge == 0 {
        println!("  VERDICT: the supply of 2 MB-contiguous memory is gone, machine-wide. Every \
                   coverage figure above is void as a prediction, including the stall, because the \
                   process measuring is the one that ate the memory.");
    } else if big_huge < (big.len() / (1 << 20)) as u64 {
        println!("  VERDICT: a new mapping still gets them while a big one stalls, so the limit \
                   belongs to the mapping - build the pool in segments.");
    } else {
        println!("  VERDICT: the big mapping got everything it asked for, and there is nothing to fix.");
    }
}

