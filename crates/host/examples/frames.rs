//! What a frame of host bookkeeping costs, over many frames, watch live or not.
//!
//! A single frame's number is not a measurement - it carries the first pagemap read, the first
//! allocation of every vector, the whole cold start. This runs a frame sequence and reports the
//! median and the worst, which is what a frame budget is actually argued with.
//!
//!   cargo run --offline --release --example frames -p host
//!   sudo setcap cap_sys_ptrace+ep target/release/examples/frames && ./target/release/examples/frames
//!
//! The second form is the one that matters now: the watch used to need the whole root, and needs only one
//! capability on this binary — see "Getting the watch" in `docs/uma.md` for why the order of the open and
//! `PR_SET_DUMPABLE` is what makes that possible.
//!
//! The traffic shape is the reference line's, not an invented one: it writes **112 MiB a frame**, which is
//! the ~115 MB a frame the reference's per-kind copy table puts through the CPU (48.6 MB of buffer copies out,
//! 28.2 MB of texture uploads, the rest readback and constants). Writing less would flatter us.

use std::time::Duration;

use host::Host;
use pool::{Locality, HUGE};
use resident::Model;

fn main() {
	let resources = 256usize;
	let frames = 60usize;
	// Huge pages the CPU rewrites on every frame: 56 of them is 112 MiB, the reference's measured frame.
	let writes = 56usize;
	let mut host = Host::map(resources * 2 * HUGE, Model::default()).expect("map");
	for i in 0..resources {
		host.register(
			host.pool().addr() + i * 2 * HUGE,
			2 * HUGE,
			1 << 19,
			Locality::Scattered,
		);
	}
	let base = host.pool().addr();
	let mut times: Vec<Duration> = Vec::with_capacity(frames);
	let mut last = String::new();
	// Credited across the run, because a resource written every frame leaves the pool and stops earning the
	// credit — one frame's line would over- or understate depending on when residency decided, and the number
	// that matters is what the run avoided in total.
	let mut saved = 0usize;
	let mut moved = 0usize;

	for frame in 0..frames {
		// A frame that samples a fifth of the table, and every fifth frame has the CPU rewrite
		// thirty pages of it - the shape the title's texture uploads have.
		for i in (0..resources).step_by(resources / 20) {
			host.bind(base + i * 2 * HUGE, 2 * HUGE);
		}
		// Every frame writes, because that is what the reference's table says a frame does. One byte per
		// huge page is enough to dirty it: the watch reports the page, not the byte count.
		for i in 0..writes {
			// SAFETY: inside the pool, one page per registered resource.
			unsafe { *((base + i * 2 * HUGE) as *mut u8) = frame as u8 };
		}
		// The seam: what the title placed since the last frame becomes a residency entry. This example creates
		// nothing through the device, so it drains an empty queue — but it is on the frame's path in the real
		// layer, and its cost belongs in the number printed below rather than outside it.
		host.adopt();
		let line = host.end_frame();
		times.push(line.host);
		saved += line.not_copied;
		moved += line.moves;
		last = line.to_string();
	}

	times.sort_unstable();
	let median = times[times.len() / 2];
	let p90 = times[times.len() * 9 / 10];
	let worst = times[times.len() - 1];
	println!(
		"{} frames over a {} MiB pool, watch {}",
		frames,
		host.pool().len() >> 20,
		if host.watched() { "scan" } else { "NONE" }
	);
	println!("last frame: {last}");
	println!(
		"host bookkeeping per frame: median {:.1} us, p90 {:.1} us, worst {:.1} us — {:.2}%, {:.2}% and \
		 {:.2}% of a 33.3 ms frame",
		median.as_secs_f64() * 1e6,
		p90.as_secs_f64() * 1e6,
		worst.as_secs_f64() * 1e6,
		median.as_secs_f64() * 1e6 / 33_333.0 * 100.0,
		p90.as_secs_f64() * 1e6 / 33_333.0 * 100.0,
		worst.as_secs_f64() * 1e6 / 33_333.0 * 100.0
	);
	println!(
		"{:.0} MiB a frame written by the CPU (the reference's ~115 MB); credited as never copied: \
		 {:.0} MiB of the {:.0} MiB written, with {} promotions to the VRAM cache",
		writes * 2,
		saved as f64 / (1 << 20) as f64,
		writes * frames * 2,
		moved,
	);
	println!(
		"a promoted resource's writes are NOT credited: it now has a device-local copy, so refreshing it \
		 really does cross the link — the credit stops where the saving stops");
	println!(
		"pool's huge pages in place: {:.0} MB of {} MB",
		host.pool().huge_bytes_in_place() as f64 / (1 << 20) as f64,
		host.pool().len() / (1 << 20),
	);
	println!(
		"for comparison, the reference layer's preparing is 62,000 us - {:.0} times the worst \
		 frame here",
		62_000.0 / (worst.as_secs_f64() * 1e6)
	);
}
