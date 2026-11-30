//! What a watched write costs end to end, in this implementation rather than in a C spike.
//!
//! cargo run --offline --release --example cost -p watch        (needs the privilege)

use std::thread;
use std::time::{Duration, Instant};

use pool::{Pool, HUGE};
use watch::Watch;

fn main() {
	if let Err(e) = watch::available() {
		println!("no privilege for userfaultfd ({e}); run as root or with cap_sys_ptrace");
		return;
	}
	let pages = 256usize;
	let pool = Pool::map(pages * HUGE, Default::default()).expect("map");
	let watch = Watch::over_pool(&pool).expect("watch");

	// Each write blocks until the monitor clears the protection, so this is the cost the title's
	// thread actually pays - queue, wake-up, ioctl, wake back - not the cost of the report.
	let start = Instant::now();
	for i in 0..pages {
		unsafe { *((pool.addr() + i * HUGE) as *mut u8) = 1 };
	}
	let per_write = start.elapsed().as_nanos() as f64 / pages as f64;

	let mut seen = watch.pending();
	let until = Instant::now() + Duration::from_secs(5);
	while seen < pages && Instant::now() < until {
		thread::sleep(Duration::from_micros(200));
		seen = watch.pending();
	}
	let runs = watch.drain();
	println!(
		"{pages} writes over {} MB: {:.0} ns each end to end, {seen} reported, coalesced to {} \
		 runs",
		pages * 2,
		per_write,
		runs.len()
	);
	println!(
		"a 30 fps frame is 33,333,000 ns, so a frame can afford {:.0} of these",
		33_333_000.0 / per_write
	);
}
