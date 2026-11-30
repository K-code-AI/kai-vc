//! What a frame of host bookkeeping costs, over many frames, watch live or not.
//!
//! A single frame's number is not a measurement - it carries the first pagemap read, the first
//! allocation of every vector, the whole cold start. This runs a frame sequence and reports the
//! median and the worst, which is what a frame budget is actually argued with.
//!
//!   cargo run --offline --release --example frames -p host
//!   sudo ./target/release/examples/frames        (with the watch, which needs the privilege)

use std::time::Duration;

use host::Host;
use pool::{Locality, HUGE};
use resident::Model;

fn main() {
	let resources = 256usize;
	let frames = 60usize;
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

	for frame in 0..frames {
		// A frame that samples a fifth of the table, and every fifth frame has the CPU rewrite
		// thirty pages of it - the shape the title's texture uploads have.
		for i in (0..resources).step_by(resources / 20) {
			host.bind(base + i * 2 * HUGE, 2 * HUGE);
		}
		if frame % 5 == 0 {
			for i in 0..30usize {
				unsafe { *((base + i * 2 * HUGE) as *mut u8) = frame as u8 };
			}
		}
		let line = host.end_frame();
		times.push(line.host);
		last = line.to_string();
	}

	times.sort_unstable();
	let median = times[times.len() / 2];
	let worst = times[times.len() - 1];
	println!("{} frames over a {} MB pool, watch {}", frames, resources * 2, if host.watched() { "scan" } else { "NONE" });
	println!("last frame: {last}");
	println!(
		"host bookkeeping per frame: median {:.1} us, worst {:.1} us, which is {:.2}% and {:.2}% \
		 of a 33.3 ms frame",
		median.as_secs_f64() * 1e6,
		worst.as_secs_f64() * 1e6,
		median.as_secs_f64() * 1e6 / 33_333.0 * 100.0,
		worst.as_secs_f64() * 1e6 / 33_333.0 * 100.0
	);
	println!(
		"for comparison, the reference layer's preparing is 62,000 us - {:.0} times the worst \
		 frame here",
		62_000.0 / (worst.as_secs_f64() * 1e6)
	);
}
