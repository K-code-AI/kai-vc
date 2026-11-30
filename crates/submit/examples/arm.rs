//! What re-arming costs, as a curve rather than a figure.
//!
//!     sudo cargo run --release --example arm -p submit
//!
//! Two measurements in this repo looked incompatible and were both mine. Re-protecting a whole 2 GB
//! pool with one `UFFDIO_WRITEPROTECT` costs **12.3 ms - 12,304 ns a page** (`asking`). The host
//! crate, which re-arms each bound resource separately, measured **127 µs a frame over 256 binds** -
//! about 500 ns a bind, twenty times under the per-page figure. Both cannot describe the same ioctl
//! unless the cost is not simply per page.
//!
//! So this asks the kernel the same thing at six sizes and reports the shape: ns a call, and ns a
//! page. If cost is mostly fixed, the host's per-bind asking is affordable and the answer to a big
//! pool is to keep asking in pieces. If cost is per page, the host crate's 127 µs was measured on
//! resources smaller than the ones the title will bind, and the design has to stop re-arming things
//! it has not consumed.
//!
//! Needs CAP_SYS_PTRACE; says so and stops without it.

use std::time::Instant;
use pool::{MapHint, Pool};
use watch::scan::Scan;

const HUGE: usize = 2 << 20;
const PAGES: usize = 1024;

fn main() {
    let pool = match Pool::map(PAGES * HUGE, MapHint::default()) {
        Ok(p) => p,
        Err(e) => return println!("host: cannot map: {e}"),
    };
    if let Err(e) = pool.populate() {
        println!("host: populate declined ({e}); pages will fault in as we go");
    }
    let scan = match Scan::over_pool(&pool) {
        Ok(s) => s,
        Err(e) => return println!("host: the pool is not watched ({e}); run under sudo."),
    };

    // Hypothesis for the cliff: above some size the range stops being backed by 2 MB pages, and the
    // kernel re-protects 4 KB entries instead - 512 times as many. The pool can say what is huge, so
    // the claim is checkable here rather than asserted afterwards.
    println!("pool: {} of {} MB backed by 2 MB pages",
        pool.huge_bytes_in_place() / (1 << 20), pool.len() / (1 << 20));
    println!();
    println!("re-protecting a watched pool, by size of the asking:");
    println!("  {:>6}  {:>12}  {:>12}  {:>10}", "pages", "MB", "ns a call", "ns a page");
    for pages in [1usize, 2, 8, 32, 128, 512, 576, 640, 768, 896, PAGES] {
        let len = pages * HUGE;
        // Warm the case, then take the best of a handful: the question is the shape of the curve,
        // and one sample of a kernel call answers nothing.
        let mut best = u128::MAX;
        for _ in 0..7 {
            let start = Instant::now();
            scan.arm(pool.addr(), len).expect("arm");
            let took = start.elapsed().as_nanos();
            if took < best {
                best = took;
            }
        }
        println!("  {:>6}  {:>12.1}  {:>12.0}  {:>10.0}",
            pages, len as f64 / (1 << 20) as f64, best as f64, best as f64 / pages as f64);
    }
    println!();
    println!("read the last column, not the first: a flat ns-a-page line means the cost is the");
    println!("pages, and the host crate must stop re-arming what it has not consumed. A line that");
    println!("falls with size means the cost is the call, and a big pool is asked about in pieces.");
}
