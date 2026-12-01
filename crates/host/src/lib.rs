//! The frame, in one place, with the host's own cost printed every frame.
//!
//! The reference layer spends 62 ms a frame in `preparing` against 22.6 ms on the card. That is not
//! the driver and not the title: it is host code that nobody timed per frame. So the first rule of
//! this crate is that **the host's own bookkeeping is measured and printed from the first frame**,
//! before there is anything to be slow about, so that a regression shows up as a number in the log
//! rather than as a game that got sluggish.
//!
//! The second rule is the shape of the work. A frame is told what it touched - the resources the
//! card bound, the pages the watch says were written - and the host never asks the whole table a
//! question. `end_frame` costs what the frame did, not what exists.

pub mod backing;

use std::io;
use std::time::{Duration, Instant};

use pool::{Locality, Pool, HUGE};
use resident::{FrameReport, Model, Residency, Tier};
use watch::scan::Scan;

/// What one frame cost and changed. This is the row the ordinary log writes.
#[derive(Clone, Debug)]
pub struct FrameLine {
	pub frame: u64,
	/// Time spent in the host's own bookkeeping, which is the number that must stay small.
	pub host: Duration,
	/// Resources the card bound this frame.
	pub bound: usize,
	/// Pages the CPU wrote, from the watch or from declared writes.
	pub dirty_pages: usize,
	pub dirty_bytes: usize,
	/// Placement changes committed, and the bytes they will move across the boundary.
	pub moves: usize,
	pub boundary_bytes: usize,
	/// Entries reconsidered - the touched ones, never the whole table.
	pub considered: usize,
	/// Bytes the CPU wrote into a resource the card samples **in place**, which is traffic that never
	/// crosses the link. The baseline to compare against is the reference line's measured copy volume —
	/// 48.6 MB a frame out of the CPU at 1.79 GB/s — because this number is that table deleted.
	pub not_copied: usize,
	/// Whether the pool is being watched. Unwatched is a degraded mode, not a normal one, and it
	/// belongs in every line while it lasts.
	pub watched: bool,
}

impl std::fmt::Display for FrameLine {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			f,
			"frame {:>6}: host {:>7.1} us | bound {:>4} | dirty {:>4} pages {:>5} MB | moves {} \
			 ({:>4} KB) | considered {:>4} | not copied {:>6.1} MB | watch {}",
			self.frame,
			self.host.as_secs_f64() * 1e6,
			self.bound,
			self.dirty_pages,
			self.dirty_bytes / (1 << 20),
			self.moves,
			self.boundary_bytes / 1024,
			self.considered,
			self.not_copied as f64 / (1 << 20) as f64,
			if self.watched { "scan" } else { "NONE" }
		)
	}
}

/// The pool, its watch, and the placement decisions taken from what the frame touched.
pub struct Host {
	pool: Pool,
	/// `None` means the machine refused the watch, so writes have to be declared by whoever makes
	/// them. Loudly: the frame line says so until it is fixed.
	watch: Option<Scan>,
	resident: Residency,
	/// Pages found written since the last frame, counted as they were found.
	dirty_pages: usize,
	dirty_bytes: usize,
	/// Ranges bound since the last frame, for the count in the line.
	bound: usize,
	/// Host bookkeeping accumulated across the frame, not just at its end: the scan happens where
	/// the card is told about a resource, so timing only `end_frame` would hide nearly all of it.
	host_work: Duration,
	/// Writes declared by callers while unwatched.
	declared: Vec<(usize, usize)>,
	/// Bytes this frame wrote into resources sampled in place. See [`Host::credit`].
	not_copied: usize,
	frame: u64,
}

impl Host {
	/// Map the title's memory and watch it. A refusal to watch is not fatal - the layer still has to
	/// run, and say so - but anything else about the mapping is.
	pub fn map(len: usize, model: Model) -> io::Result<Host> {
		let pool = Pool::map(len, Default::default())?;
		Ok(Host::over(pool, model))
	}

	pub fn over(pool: Pool, model: Model) -> Host {
		let resident = Residency::new(pool.addr(), pool.len(), HUGE, model);
		let watch = match Scan::over_pool(&pool) {
			Ok(scan) => Some(scan),
			Err(e) => {
				eprintln!(
					"host: the pool is NOT watched ({e}); writes must be declared and the frame \
					 line will say watch NONE until this is fixed"
				);
				None
			}
		};
		Host {
			pool,
			watch,
			resident,
			dirty_pages: 0,
			dirty_bytes: 0,
			bound: 0,
			host_work: Duration::ZERO,
			declared: Vec::new(),
			not_copied: 0,
			frame: 0,
		}
	}

	pub fn pool(&self) -> &Pool {
		&self.pool
	}

	pub fn watched(&self) -> bool {
		self.watch.is_some()
	}

	pub fn register(&mut self, addr: usize, bytes: usize, texels: usize, locality: Locality) {
		self.resident.register(addr, bytes, texels, locality);
	}

	/// Credit the frame for writes the card does not need anyone to copy.
	///
	/// This is the number the project exists to produce. A conventional layer takes what the CPU wrote and
	/// moves it across the link — measured at **1.79 GB/s** on this machine with resizable BAR off — before
	/// the card may read it. When the resource is sampled in place, those bytes cross nothing, and the frame
	/// says so, because "the bar is a copy-deletion problem" is only a claim until the log carries the bytes.
	///
	/// Two cases are deliberately **not** counted:
	///
	/// - a resource in the VRAM cache: its write *does* cause a refresh copy across the link, and counting it
	///   would turn the headline number into a fiction;
	/// - a range residency has no entry for: nothing decided that resource should stay in the pool, so the
	///   saving is an assumption rather than a decision. An understated number is reviewable; an overstated
	///   one gets believed.
	fn credit(&mut self, tier: Option<Tier>, len: usize) {
		if matches!(tier, Some(Tier::PoolDirect)) {
			self.not_copied += len;
		}
	}

	/// The card is about to sample this.
	///
	/// The watch is consulted **here**, not at end of frame: if a cached copy is stale, the host has
	/// to know before the draw, not after. Discovering the write at the end of the frame that sampled
	/// it is a one-frame-stale picture of the world, and a stale texture is exactly the kind of bug
	/// that gets blamed on the driver.
	pub fn bind(&mut self, addr: usize, len: usize) {
		let start = Instant::now();
		self.bound += 1;
		// Read the placement *before* the scan updates residency: the question is whether the bytes this frame
		// wrote had to be copied, and a decision the frame is only about to make has not been made yet.
		let tier = self.resident.tier_of(addr);
		self.resident.note_bound(addr, len);
		if let Some(scan) = self.watch.as_ref() {
			// take, not dirty: asking without re-arming leaves every written page unprotected and
			// therefore reported again on every later frame, which would tell residency that a page
			// written once a second is written every frame, and talk it out of a copy it should make.
			let dirty = scan.take(addr, len).unwrap_or_default();
			if !dirty.is_empty() {
				// Pages counted per range, not as one division of the total: a scan can report two separate
				// runs, and dividing their sum rounds the pair down once instead of each. This was changed by
				// accident while adding the credit below, which is what the watched test would have caught.
				let written = dirty.iter().map(|d| d.len).sum::<usize>();
				self.dirty_pages += dirty.iter().map(|d| d.len / HUGE).sum::<usize>();
				self.dirty_bytes += written;
				self.credit(tier, written);
				self.resident.note_written(&dirty);
			}
		}
		self.host_work += start.elapsed();
	}

	/// A write made by the CPU that the watch could not see, because there is no watch. Ignored when
	/// watching, since the scan is the authority and double-counting would be worse than silence.
	pub fn note_cpu_write(&mut self, addr: usize, len: usize) {
		if self.watch.is_none() {
			self.declared.push((addr, len));
		}
	}

	/// Close the frame: let residency decide, and say what the frame cost. The work of finding out
	/// what changed happened during the frame, at each bind.
	pub fn end_frame(&mut self) -> FrameLine {
		let start = Instant::now();
		let declared = std::mem::take(&mut self.declared);
		for (addr, len) in declared {
			let first = addr & !(HUGE - 1);
			let last = (addr + len).next_multiple_of(HUGE);
			self.dirty_pages += (last - first) / HUGE;
			self.dirty_bytes += last - first;
			let tier = self.resident.tier_of(addr);
			self.credit(tier, last - first);
			self.resident.note_written(&[watch::Dirty { addr: first, len: last - first }]);
		}
		let FrameReport { moves, copied_bytes, considered, .. } = self.resident.end_frame();
		self.host_work += start.elapsed();
		let line = FrameLine {
			frame: self.frame,
			host: std::mem::replace(&mut self.host_work, Duration::ZERO),
			bound: std::mem::replace(&mut self.bound, 0),
			dirty_pages: std::mem::replace(&mut self.dirty_pages, 0),
			dirty_bytes: std::mem::replace(&mut self.dirty_bytes, 0),
			moves: moves.len(),
			boundary_bytes: copied_bytes,
			considered,
			not_copied: std::mem::replace(&mut self.not_copied, 0),
			watched: self.watch.is_some(),
		};
		self.frame += 1;
		line
	}

}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_write_into_a_resource_sampled_in_place_is_traffic_we_never_copied() {
		let mut host = Host::map(8 * HUGE, Model::default()).expect("map");
		let base = host.pool().addr();
		host.register(base, 4 * HUGE, 1 << 20, Locality::Scattered);
		// The tier at registration is `PoolDirect`: the card reads these bytes where they are.
		assert_eq!(host.resident.tier_of(base), Some(Tier::PoolDirect));
		host.credit(host.resident.tier_of(base), 2 * HUGE);
		let line = host.end_frame();
		assert_eq!(line.not_copied, 2 * HUGE, "the reference line would have put these 2 MiB over the link");
		assert_eq!(
			host.end_frame().not_copied,
			0,
			"and the number belongs to one frame, not to the run"
		);
	}

	#[test]
	fn a_write_we_would_have_to_copy_anyway_is_not_claimed_as_saved() {
		let mut host = Host::map(8 * HUGE, Model::default()).expect("map");
		// A VRAM-cached resource is refreshed across the link when the CPU writes it. Counting that as saved
		// would be the exact kind of optimism that makes a headline number worthless.
		host.credit(Some(Tier::VramCache), 4 * HUGE);
		// A range residency has no entry for: nothing decided it stays in the pool, so there is no decision
		// to report a saving against.
		host.credit(None, 4 * HUGE);
		assert_eq!(host.end_frame().not_copied, 0, "understating is reviewable, overstating gets believed");
	}

	#[test]
	fn a_declared_write_counts_only_when_the_scan_cannot_see_it() {
		let mut host = Host::map(8 * HUGE, Model::default()).expect("map");
		let base = host.pool().addr();
		host.register(base, 4 * HUGE, 1 << 20, Locality::Scattered);
		host.note_cpu_write(base, 2 * HUGE);
		let line = host.end_frame();
		if host.watched() {
			assert_eq!(line.not_copied, 0, "the scan is the authority while it runs; a declared write must not double-count");
		} else {
			assert_eq!(line.not_copied, 2 * HUGE, "with no scan, a declared write into an in-place resource is still traffic we did not copy");
		}
	}

	#[test]
	fn the_line_carries_the_number_it_was_built_for() {
		let mut host = Host::map(8 * HUGE, Model::default()).expect("map");
		host.credit(Some(Tier::PoolDirect), 3 * HUGE);
		let text = host.end_frame().to_string();
		assert!(text.contains("not copied"), "the frame line must say what it deleted: {text}");
		assert!(text.contains("6.0 MB"), "with the bytes in it — 3 huge pages of 2 MiB — not just the words: {text}");
	}

	#[test]
	fn the_line_counts_what_the_frame_did() {
		let mut host = Host::map(32 * HUGE, Model::default()).expect("map");
		for i in 0..4usize {
			host.register(
				host.pool().addr() + i * 4 * HUGE,
				4 * HUGE,
				1 << 20,
				Locality::Scattered,
			);
		}
		let base = host.pool().addr();
		host.bind(base, 4 * HUGE);
		host.bind(base + 8 * HUGE, 4 * HUGE);
		host.note_cpu_write(base + 8 * HUGE, 2 * HUGE);
		let line = host.end_frame();
		assert_eq!(line.bound, 2);
		assert_eq!(line.frame, 0);
		// Watching or not, the frame must be able to say what it did.
		if host.watched() {
			// Nothing wrote to the bound ranges, so a correct scan says so; the declared write is
			// ignored while watching, because the scan is the authority.
			assert_eq!(line.dirty_pages, 0, "a scan invented dirt: {line}");
		} else {
			assert_eq!(line.dirty_pages, 2, "a declared two-megabyte write was not two pages: {line}");
		}
		assert!(line.to_string().contains("watch"), "{line}");
	}

	#[test]
	fn bookkeeping_is_not_the_problem_with_a_full_table() {
		// A pool big enough for 256 resources, a frame that touches twenty of them and writes thirty
		// pages. The reference layer's shape would be a loop over all 256 every frame; ours is a
		// loop over what happened, and this is the assertion that says so in time rather than adjectives.
		let resources = 256usize;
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
		let touched: Vec<usize> = (0..resources).step_by(resources / 20).collect();
		for &i in &touched {
			host.bind(base + i * 2 * HUGE, 2 * HUGE);
		}
		for i in 0..30usize {
			host.note_cpu_write(base + i * 2 * HUGE, HUGE);
		}
		let line = host.end_frame();
		assert_eq!(line.bound, touched.len());
		let budget = Duration::from_millis(5);
		assert!(
			line.host < budget,
			"a frame of bookkeeping took {:?}, over the {budget:?} it may cost: {line}",
			line.host
		);
		eprintln!("{line}");
	}

	#[test]
	fn a_frame_that_did_nothing_costs_nothing_to_describe() {
		let mut host = Host::map(64 * HUGE, Model::default()).expect("map");
		for i in 0..64usize {
			host.register(
				host.pool().addr() + i * HUGE,
				HUGE,
				1 << 18,
				Locality::Coherent,
			);
		}
		let line = host.end_frame();
		assert_eq!(line.considered, 0, "an idle frame reconsidered resources");
		assert!(line.host < Duration::from_micros(200), "idle frame took {:?}", line.host);
	}

	/// The ordering property the design rests on: a write that happened before the card was told
	/// about a resource is known in the same frame, not the next one.
	#[test]
	fn a_write_before_the_bind_is_seen_by_that_frame() {
		if watch::available().is_err() {
			eprintln!("skipping: no privilege for userfaultfd");
			return;
		}
		let mut host = Host::map(8 * HUGE, Model::default()).expect("map");
		let base = host.pool().addr();
		host.register(base, 4 * HUGE, 1 << 20, Locality::Scattered);
		unsafe { *(base as *mut u8) = 7 };
		host.bind(base, 4 * HUGE);
		let line = host.end_frame();
		assert!(line.dirty_pages >= 1, "the write landed before the bind and the frame missed it: {line}");
		assert!(
			line.not_copied >= HUGE,
			"the frame saw the write and still did not credit it: {line}"
		);
		// And it is not reported again: re-arming is what makes each write count once.
		host.bind(base, 4 * HUGE);
		let next = host.end_frame();
		assert_eq!(next.dirty_pages, 0, "the same write was counted twice: {next}");
	}

	#[test]
	fn a_watched_pool_says_watch_scan() {
		if watch::available().is_err() {
			eprintln!("skipping: no privilege for userfaultfd, so the watch cannot be tested here");
			return;
		}
		let host = Host::map(8 * HUGE, Model::default()).expect("map");
		assert!(host.watched(), "the machine allowed userfaultfd and the host still says NONE");
	}
}
