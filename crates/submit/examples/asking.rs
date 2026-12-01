//! One asking per thing, or one asking for the frame - measured on our own watch.
//!
//!     sudo cargo run --release --example asking -p submit
//!
//! `docs/knowledge.md` puts the reference layer's flush at 9.5 ms over 71,576 steps, and reading its
//! source (`victory-gpu/src/host.rs::flush_all`, `shadow.rs::nothing_new`) says what each step did: a
//! bounds check, two atomic loads, sometimes a mutex, and **one write-watch asking of its own**
//! through `watch::nothing_new_single`. A batched form of that call exists - `nothing_new_all`,
//! behind `VICTORY_NEW_BATCH` - and defaults off, and the launcher does not set it. So the 132 ns a
//! step is a per-copy kernel asking, and the question for us is what that shape costs on *our*
//! mechanism, since we are not free to copy theirs.
//!
//! Three ways to answer the same question - "which of this frame's resources were written" - over a
//! real watched pool:
//!
//!   1. ask per item, the reference's shape
//!   2. ask once for the whole watched range, which is what `scan::Scan::take` does
//!   3. ask once and then find which resources the dirty pages belong to, which is what the host
//!      layer actually needs, and which is the only version of the three that produces work to do
//!
//! Needs CAP_SYS_PTRACE, because `vm.unprivileged_userfaultfd` is 0 on this machine; without it the
//! watch refuses and this says so and stops.

use std::time::Instant;
use submit::Tracker;
use pool::{MapHint, Pool};
use watch::scan::Scan;

const HUGE: usize = 2 << 20;
const PAGES: usize = 1024;
const ITEMS: u32 = 8947;
const WRITTEN: usize = 341;
const FLUSHES: usize = 8;
const FRAMES: usize = 40;
const FRAME_BUDGET_MS: f64 = 33.3;

fn main() {
    let pool = match Pool::map(PAGES * HUGE, MapHint::default()) {
        Ok(p) => p,
        Err(e) => return println!("host: cannot map {} MB: {e}", PAGES * HUGE / (1 << 20)),
    };
    // Prefaulting is best effort: the watch's own check writes a byte, so a failure here
    // only means the first frame pays its faults.
    if let Err(e) = pool.populate() {
        println!("host: populate declined ({e}); the first frames will fault in their own pages");
    }
    let scan = match Scan::over_pool(&pool) {
        Ok(s) => s,
        Err(e) => return println!(
            "host: the pool is not watched ({e}). This needs CAP_SYS_PTRACE, since \
             vm.unprivileged_userfaultfd is 0 here; run it under sudo."
        ),
    };

    // The reference's population: 8,947 resources across the watched range, so about eight share a
    // page - which is why the per-page answer has to be turned back into per-resource work at all.
    let item_len = (PAGES * HUGE) / ITEMS as usize;
    let mut tracker = Tracker::new(HUGE as u64);
    for i in 0..ITEMS {
        tracker.add((pool.addr() + i as usize * item_len) as u64, item_len as u64);
    }

    let mut per_item = Vec::with_capacity(FRAMES);
    let mut whole_ask = Vec::with_capacity(FRAMES);
    let mut ask_and_own = Vec::with_capacity(FRAMES);
    let mut re_arm = Vec::with_capacity(FRAMES);
    let mut found = (0usize, 0usize);

    // The order is the whole point. `dirty` only reads the kernel's answer, so the first two
    // timings see the same writes; `take` reads it and re-arms, so it goes last and is also what
    // makes the next frame possible. The first version of this example re-armed inside the first
    // timing, so the second and third measured a pool that had just been cleared and reported
    // nothing dirty at all - which reads exactly like "the watch is broken" and means only that the
    // bench wiped its own evidence.
    for frame in 0..FRAMES {
        for f in 0..FLUSHES {
            for i in 0..(WRITTEN / FLUSHES) {
                let id = (frame * 7 + f * 13 + i * 37) % ITEMS as usize;
                unsafe { std::ptr::write_volatile((pool.addr() + id * item_len) as *mut u8, 1u8) };
            }
        }

        // 1. The reference's shape: one asking per resource.
        let start = Instant::now();
        for i in 0..ITEMS {
            let addr = pool.addr() + i as usize * item_len;
            let _ = scan.dirty(addr, item_len);
        }
        per_item.push(start.elapsed().as_nanos() as u64);

        // 2. One asking for the frame, same answer, one call. Control against the per-page figure
        //    in docs/uma.md, and no re-arm, so it is a pure measurement of the asking.
        let start = Instant::now();
        let dirty = scan.dirty(pool.addr(), pool.len()).expect("whole-range ask");
        whole_ask.push(start.elapsed().as_nanos() as u64);

        // 3. What the host layer actually does: one asking that also re-arms, then the lookup
        //    turning dirty pages into the resources on them.
        let start = Instant::now();
        let taken = scan.take(pool.addr(), pool.len()).expect("take");
        let mut owners = 0usize;
        for d in &taken {
            owners += tracker.note_written_at(d.addr as u64, d.len as u64);
        }
        let flush = tracker.flush();
        ask_and_own.push(start.elapsed().as_nanos() as u64);
        found = (owners, flush.ids.len());
        let _ = dirty;

        // 4. The re-arm on its own, so a slow line above can be attributed to the ioctl or to the
        //    reading rather than to the shape.
        let start = Instant::now();
        scan.arm(pool.addr(), pool.len()).expect("arm");
        re_arm.push(start.elapsed().as_nanos() as u64);
    }

    let median = |v: &[u64]| v[v.len() / 2] as f64 / 1e6;
    let a = median(&mut per_item);
    let b = median(&mut whole_ask);
    let c = median(&mut ask_and_own);
    let d = median(&mut re_arm);

    println!("{} items of {} KB across {} MB watched, {} written a frame in {} bursts",
        ITEMS, item_len / 1024, PAGES * HUGE / (1 << 20), WRITTEN, FLUSHES);
    println!();
    println!("  one asking per resource, the old shape   {a:>7.3} ms a frame");
    println!("  one asking for the frame                 {b:>7.3} ms a frame   {:.0}x cheaper", a / b);
    println!("  that asking plus finding the owners      {c:>7.3} ms a frame");
    println!("  the re-arm on its own                    {d:>7.3} ms a frame");
    println!();
    println!("  the re-arm, frame by frame, because a median hides a first frame:");
    println!("    frame 0 {:.1} ms   frame {} {:.1} ms   frame {} {:.1} ms",
        re_arm[0] as f64 / 1e6, FRAMES / 2, re_arm[FRAMES / 2] as f64 / 1e6,
        FRAMES - 1, re_arm[FRAMES - 1] as f64 / 1e6);
    let lo = *re_arm.iter().min().unwrap() as f64 / 1e6;
    let hi = *re_arm.iter().max().unwrap() as f64 / 1e6;
    println!("    least {lo:.1} ms, most {hi:.1} ms over {FRAMES} frames of re-protecting 2 GB");
    println!();
    println!("  per asking: the old shape pays {:.0} ns a resource; the whole-range ask pays \
             {:.0} ns a page,",
        a * 1e6 / ITEMS as f64, b * 1e6 / PAGES as f64);
    println!("  which is what docs/uma.md measured at 308 ns a page - read that figure off this line");
    println!("  before trusting either. The re-arm on its own is {:.0} ns a page here, which is the",
        d * 1e6 / PAGES as f64);
    println!("  4 KB-backed side of the cliff in docs/uma.md - see --example arm for the whole curve.");
    println!("  against a {FRAME_BUDGET_MS} ms frame: old shape {:.1}%, ours {:.2}%",
        a / FRAME_BUDGET_MS * 100.0, c / FRAME_BUDGET_MS * 100.0);
    println!();
    println!("  and the useful part is only in the third line: {found:?} resources found and queued,");
    println!("  which the first two lines do not produce at any price.");
}
