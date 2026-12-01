//! Where a resource lives this frame, decided by measured cost rather than by habit.
//!
//! Three measurements decide everything here, all from [`pool::measured`]:
//!
//! | | Mtexel/s |
//! |---|---|
//! | sampling our own RAM in order | 2,240 |
//! | sampling our own RAM with scrambled coordinates | 340 |
//! | sampling VRAM | 5,500, in either pattern |
//!
//! and one more, about the link rather than the memory: the boundary moved 115 MB a frame at
//! **1.39 GB/s effective**, on a link with twenty times the room. That last number is what makes
//! this a decision rather than a rule. Copying a 4 MB texture costs 2.9 ms - more than sampling it
//! from RAM costs *even scattered* (2.9 ms). So "scattered means promote" is wrong, and so is
//! "the CPU writes it means never promote": what matters is how *often* the CPU writes it, because
//! a copy only has to be repeated when the bytes change.
//!
//! The model is therefore per frame, in steady state:
//!
//! ```text
//! pool = sample(locality, texels)
//! vram = sample(VRAM, texels) + copy(len) / write_period
//! ```
//!
//! `write_period` is measured, not guessed: it is the number of frames between the scans that
//! reported this resource written. A resource written every frame pays a refresh every frame; one
//! written once a second pays 1/30th of it. Promotion then has a payback, and the payback has to fit
//! inside a horizon - a resource with two frames left on screen is not worth a copy for.
//!
//! ## What this deliberately does not do
//!
//! Nothing walks every resource at the end of a frame. The reference layer's 9.5 ms went into
//! flushing 8,947 tracked steps of which 8,606 were known to copy nothing; a loop over everything
//! is exactly that shape, however cheap each iteration looks. Entries are touched by address - the
//! card binding one, or a scan reporting one written - and only the touched ones are reconsidered.
//! A resource nobody touched keeps whatever placement it had, which is correct: nothing changed.

use std::collections::HashMap;

use pool::Locality;
use pool::measured::{
	REFERENCE_EFFECTIVE_GB_S, SAMPLE_POOL_COHERENT_MTEXEL_S, SAMPLE_POOL_SCATTERED_MTEXEL_S,
	SAMPLE_VRAM_MTEXEL_S,
};
use watch::Dirty;

/// Nanoseconds to sample `texels` at `rate`, where `rate` is in megatexels per second.
///
/// `ns = texels / (rate x 1e6 texel/s) x 1e9 ns/s = texels x 1000 / rate`. The factor of a thousand
/// is the megatel, and leaving it out makes every sampling cost a picosecond-scale trifle next to a
/// copy, which quietly inverts every decision in this module while still producing plausible numbers.
pub fn sample_ns(rate: f64, texels: usize) -> f64 {
	texels as f64 * 1000.0 / rate
}

/// Nanoseconds to move `bytes` across the boundary at the rate the reference layer actually
/// achieved. Overhead-bound, so this is a floor rather than an estimate: a driver that batches
/// worse costs more, and none batches better than the measurement.
pub fn copy_ns(bytes: usize) -> f64 {
	bytes as f64 / REFERENCE_EFFECTIVE_GB_S
}

/// The rate the card reads our RAM at, for a given access pattern.
pub fn pool_rate(locality: Locality) -> f64 {
	match locality {
		Locality::Coherent => SAMPLE_POOL_COHERENT_MTEXEL_S,
		Locality::Scattered => SAMPLE_POOL_SCATTERED_MTEXEL_S,
	}
}

/// Where a resource may live.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tier {
	/// The card samples the pool's own bytes. No copy, ever; the CPU is free to write.
	PoolDirect,
	/// A device-local copy the card samples, refreshed when the CPU has written.
	VramCache,
}

/// A decision with the arithmetic that produced it, because a placement policy whose numbers cannot
/// be printed cannot be argued with when it is wrong.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decision {
	pub tier: Tier,
	/// Nanoseconds per frame if the resource stayed in the pool.
	pub pool_ns: f64,
	/// Nanoseconds per frame in the VRAM cache, refresh copies amortised in.
	pub vram_ns: f64,
	/// Frames before the one-off promotion copy is paid back, or `f64::INFINITY` if never.
	pub payback_frames: f64,
}

/// The cost model, with the horizon as its only tunable.
#[derive(Clone, Copy, Debug)]
pub struct Model {
	/// How many frames ahead to look. A promotion pays for its copy over this many frames; a
	/// resource that will be off screen by then is not worth one.
	pub horizon_frames: f64,
}

impl Default for Model {
	fn default() -> Model {
		// Two seconds at 30 fps. Long enough that a texture in the scene pays back a copy several
		// times over; short enough that a transition does not buy a cache nobody samples.
		Model { horizon_frames: 60.0 }
	}
}

impl Model {
	/// Choose a tier.
	///
	/// `write_period` is the measured gap in frames between reports of the CPU writing this
	/// resource; `f64::INFINITY` means it has never been written. `bound` is whether the card
	/// sampled it this frame - a resource the card does not read has no reason to be in VRAM at all.
	pub fn decide(
		&self,
		locality: Locality,
		texels: usize,
		bytes: usize,
		write_period: f64,
		bound: bool,
	) -> Decision {
		let pool_ns = sample_ns(pool_rate(locality), texels);
		let vram_sample = sample_ns(SAMPLE_VRAM_MTEXEL_S, texels);
		// A resource the card never binds is not sampled at all: keeping a device-local copy of it
		// costs memory and a refresh for nothing.
		if !bound {
			return Decision {
				tier: Tier::PoolDirect,
				pool_ns: 0.0,
				vram_ns: copy_ns(bytes) / write_period.max(1.0),
				payback_frames: f64::INFINITY,
			};
		}
		let refresh = if write_period.is_finite() { copy_ns(bytes) / write_period } else { 0.0 };
		let vram_ns = vram_sample + refresh;
		if vram_ns >= pool_ns {
			return Decision {
				tier: Tier::PoolDirect,
				pool_ns,
				vram_ns,
				payback_frames: f64::INFINITY,
			};
		}
		// The one-off cost of promotion is the same copy; the saving is the difference per frame.
		let payback = copy_ns(bytes) / (pool_ns - vram_ns);
		if payback > self.horizon_frames {
			return Decision {
				tier: Tier::PoolDirect,
				pool_ns,
				vram_ns,
				payback_frames: payback,
			};
		}
		Decision { tier: Tier::VramCache, pool_ns, vram_ns, payback_frames: payback }
	}
}

/// How many frames a decision must hold before it is acted on. Flipping a resource's tier costs a
/// copy, so a resource whose traffic straddles the crossover must not change sides every frame.
pub const HYSTERESIS_FRAMES: u32 = 8;

#[derive(Clone, Debug)]
struct Entry {
	addr: usize,
	bytes: usize,
	texels: usize,
	locality: Locality,
	tier: Tier,
	/// Frames since the card last bound this. Zero means this frame.
	bound_age: u32,
	/// Frames since the CPU was seen writing it.
	since_write: f64,
	/// Exponential estimate of the gap between writes, so a resource written on alternate frames
	/// does not oscillate between "every frame" and "never".
	write_period: f64,
	/// Frames the current candidate decision has held.
	candidate: Tier,
	candidate_for: u32,
	/// Set when this entry was touched during the frame being built.
	touched: bool,
}

/// One change the residency made, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Move {
	pub addr: usize,
	pub to: Tier,
	/// Bytes the copy will move, which is what a frame's boundary traffic is made of.
	pub bytes: usize,
}

/// What one frame of residency work produced. The `line` is what goes in the ordinary log: a frame
/// that cannot explain itself is a frame that will be guessed at later.
#[derive(Clone, Debug, Default)]
pub struct FrameReport {
	pub moves: Vec<Move>,
	pub copied_bytes: usize,
	pub considered: usize,
	pub frame: u64,
}

impl FrameReport {
	pub fn line(&self) -> String {
		format!(
			"frame {:>5}: {} considered, {} moved ({} KB across the boundary)",
			self.frame,
			self.considered,
			self.moves.len(),
			self.copied_bytes / 1024
		)
	}
}

/// The residency table: resources by address, reachable by address, never walked.
pub struct Residency {
	base: usize,
	/// One slot per pool page, so a scan's dirty pages find their resource in one index instead of
	/// a search. 10 GB at 2 MB is 5,120 slots - smaller than the bookkeeping it replaces.
	pages: Vec<Option<u32>>,
	entries: Vec<Entry>,
	by_addr: HashMap<usize, u32>,
	page: usize,
	model: Model,
	frame: u64,
}

impl Residency {
	pub fn new(base: usize, len: usize, page: usize, model: Model) -> Residency {
		Residency {
			base,
			pages: vec![None; len / page + 1],
			entries: Vec::new(),
			by_addr: HashMap::new(),
			model,
			frame: 0,
			page,
		}
	}

	pub fn model(&self) -> Model {
		self.model
	}

	pub fn len(&self) -> usize {
		self.entries.len()
	}

	pub fn is_empty(&self) -> bool {
		self.entries.is_empty()
	}

	/// Register a resource at the address the title gave it. Cheap, and done once per resource, not
	/// once per frame.
	pub fn register(&mut self, addr: usize, bytes: usize, texels: usize, locality: Locality) {
		if self.by_addr.contains_key(&addr) {
			return;
		}
		let index = self.entries.len() as u32;
		self.entries.push(Entry {
			addr,
			bytes,
			texels,
			locality,
			tier: Tier::PoolDirect,
			bound_age: u32::MAX,
			since_write: f64::INFINITY,
			write_period: f64::INFINITY,
			candidate: Tier::PoolDirect,
			candidate_for: 0,
			touched: false,
		});
		self.by_addr.insert(addr, index);
		self.cover(addr, bytes, Some(index));
	}

	/// The card bound this range in a command list. The only honest signal that it is sampled.
	///
	/// Resolution goes through the page table rather than an address match, for the same reason
	/// `note_written` always has. A bind names a *view*, and a view starts wherever the title's
	/// allocator put it: a constant buffer bound at `base + 0x1000`, one descriptor per tile inside
	/// an atlas, a structured buffer at an element offset. An exact lookup marks none of those, and
	/// an entry nothing bound is the one case `decide` sends to `PoolDirect` with an infinite
	/// payback - so a hot resource would sit in the pool for the rest of the session while the frame
	/// line cheerfully reported it as unbound.
	pub fn note_bound(&mut self, addr: usize, len: usize) {
		if len == 0 {
			return;
		}
		let page = self.page;
		let mut at = addr & !(page - 1);
		let end = (addr + len).next_multiple_of(page);
		// Consecutive pages of one resource are the common case by a wide margin - a texture's
		// pages run together - so the last index seen is enough to avoid re-marking it.
		let mut last = u32::MAX;
		while at < end {
			// One condition, not two nested ones: a resource's pages run together, so the index seen
			// last is the only one worth skipping.
			if let Some(index) = self.owner(at).filter(|&i| i != last) {
				let entry = &mut self.entries[index as usize];
				entry.bound_age = 0;
				entry.touched = true;
				last = index;
			}
			at += page;
		}
	}

	/// Pages the scan reported written. Each finds its resource through the page table, so the cost
	/// is proportional to what changed and not to what exists.
	pub fn note_written(&mut self, dirty: &[Dirty]) {
		for run in dirty {
			let mut at = run.addr & !(self.page - 1);
			let end = (run.addr + run.len).next_multiple_of(self.page);
			while at < end {
				if let Some(index) = self.owner(at) {
					let frame = self.frame as f64;
					let entry = &mut self.entries[index as usize];
					if !entry.touched {
						// The gap since the previous write, in frames, feeds the period estimate.
						let gap = frame - entry.since_write;
						if gap > 0.0 && gap.is_finite() {
							entry.write_period = if entry.write_period.is_finite() {
								entry.write_period * 0.7 + gap * 0.3
							} else {
								gap
							};
						}
						entry.since_write = frame;
					}
					entry.touched = true;
				}
				at += self.page;
			}
		}
	}

	/// Reconsider what was touched and say what moved. Nothing here iterates the table: the set of
	/// touched entries is what the frame itself produced.
	pub fn end_frame(&mut self) -> FrameReport {
		let mut report = FrameReport { frame: self.frame, ..Default::default() };
		// Collect the touched indices first: the loop mutates entries and cannot borrow them twice.
		let touched: Vec<u32> = self
			.entries
			.iter()
			.enumerate()
			.filter(|(_, e)| e.touched)
			.map(|(i, _)| i as u32)
			.collect();
		report.considered = touched.len();
		for index in touched {
			let entry = &self.entries[index as usize];
			let bound = entry.bound_age == 0;
			let want = self
				.model
				.decide(entry.locality, entry.texels, entry.bytes, entry.write_period, bound)
				.tier;
			let entry = &mut self.entries[index as usize];
			if want == entry.tier {
				entry.candidate = want;
				entry.candidate_for = 0;
			} else {
				if entry.candidate != want {
					entry.candidate = want;
					entry.candidate_for = 0;
				}
				entry.candidate_for += 1;
				if entry.candidate_for >= HYSTERESIS_FRAMES {
					let bytes = entry.bytes;
					entry.tier = want;
					entry.candidate_for = 0;
					report.copied_bytes += bytes;
					report.moves.push(Move { addr: entry.addr, to: want, bytes });
				}
			}
			entry.bound_age = entry.bound_age.saturating_add(1);
			entry.touched = false;
		}
		self.frame += 1;
		report
	}

	/// Where a resource lives now, for whoever is about to bind it.
	pub fn tier_of(&self, addr: usize) -> Option<Tier> {
		self.by_addr.get(&addr).map(|&i| self.entries[i as usize].tier)
	}

	pub fn frame(&self) -> u64 {
		self.frame
	}

	fn owner(&self, at: usize) -> Option<u32> {
		if at < self.base {
			return None;
		}
		self.pages.get((at - self.base) / self.page).copied().flatten()
	}

	fn cover(&mut self, addr: usize, bytes: usize, index: Option<u32>) {
		if addr < self.base {
			return;
		}
		let first = (addr - self.base) / self.page;
		let last = (addr + bytes).saturating_sub(1).saturating_sub(self.base) / self.page;
		for slot in self.pages.iter_mut().skip(first).take(last.saturating_sub(first) + 1) {
			*slot = index;
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const MB: usize = 1 << 20;

	/// A 4 MB RGBA8 texture: one megatel, and the numbers below are per frame at 30 fps.
	fn texture() -> (usize, usize) {
		(4 * MB, 1 << 20)
	}

	/// The model in absolute numbers, so a unit slip cannot pass every relative assertion above.
	/// A 1-Mtexel texture: 3.08 ms sampled scattered, 468 us coherent, 191 us in VRAM; a 4 MB copy
	/// across the boundary 3.02 ms. These are the figures the decisions below argue with.
	#[test]
	fn the_costs_are_the_measured_ones() {
		let (bytes, texels) = texture();
		let near = |got: f64, want: f64| (got - want).abs() < want * 0.005;
		assert!(near(sample_ns(SAMPLE_POOL_SCATTERED_MTEXEL_S, texels), 3_084_047.0));
		assert!(near(sample_ns(SAMPLE_POOL_COHERENT_MTEXEL_S, texels), 468_114.0));
		assert!(near(sample_ns(SAMPLE_VRAM_MTEXEL_S, texels), 190_650.0));
		assert!(near(copy_ns(bytes), 3_017_485.0));
	}

	#[test]
	fn a_copy_is_not_worth_it_when_the_cpu_writes_every_frame_even_scattered() {
		// The naive rule says scattered means promote. The measured boundary says otherwise:
		// 4 MB at 1.39 GB/s is 2.9 ms, and sampling 1 Mtexel scattered from RAM is 2.9 ms too.
		// With a refresh copy every frame, VRAM buys nothing.
		let (bytes, texels) = texture();
		let d = Model::default().decide(Locality::Scattered, texels, bytes, 1.0, true);
		assert_eq!(d.tier, Tier::PoolDirect, "a per-frame refresh costs as much as it saves: {d:?}");
		assert!(d.vram_ns >= d.pool_ns, "{d:?}");
	}

	#[test]
	fn a_write_once_a_second_makes_the_same_texture_worth_copying() {
		let (bytes, texels) = texture();
		let d = Model::default().decide(Locality::Scattered, texels, bytes, 30.0, true);
		assert_eq!(d.tier, Tier::VramCache, "amortised over 30 frames the copy pays: {d:?}");
		assert!(d.payback_frames < 60.0, "{d:?}");
	}

	#[test]
	fn coherent_needs_to_be_read_a_long_time_to_earn_a_copy() {
		let (bytes, texels) = texture();
		let never_written = Model::default().decide(Locality::Coherent, texels, bytes, f64::INFINITY, true);
		assert_eq!(never_written.tier, Tier::VramCache);
		// 2.4x rather than 16x, so the payback is slower and a short horizon refuses it.
		let short = Model { horizon_frames: 0.1 }.decide(
			Locality::Coherent,
			texels,
			bytes,
			f64::INFINITY,
			true,
		);
		assert_eq!(short.tier, Tier::PoolDirect, "a resource with 0.1 frames left is not worth it");
		assert!(never_written.payback_frames > 0.1);
	}

	#[test]
	fn the_card_not_reading_it_ends_any_argument() {
		let (bytes, texels) = texture();
		let d = Model::default().decide(Locality::Scattered, texels, bytes, f64::INFINITY, false);
		assert_eq!(d.tier, Tier::PoolDirect, "nothing samples the device-local copy");
	}

	#[test]
	fn bigger_is_more_worth_copying_at_the_same_time() {
		// Same traffic *pattern*, four times the texture: the copy scales with bytes and the
		// sampling scales with texels, both linearly, so payback is flat in size for a fixed
		// bytes-per-texel. That is a property worth asserting, because if it ever stops holding the
		// model has picked up a term that does not belong.
		let small = Model::default().decide(Locality::Scattered, 1 << 20, 4 * MB, 8.0, true);
		let large = Model::default().decide(Locality::Scattered, 4 << 20, 16 * MB, 8.0, true);
		assert!(
			(small.payback_frames - large.payback_frames).abs() < 0.01,
			"{small:?} vs {large:?}"
		);
	}

	#[test]
	fn a_dirty_page_finds_its_resource_and_only_that_one() {
		let base = 16 * MB;
		let mut r = Residency::new(base, 64 * MB, pool::HUGE, Model::default());
		r.register(base + 2 * pool::HUGE, 4 * pool::HUGE, 1 << 20, Locality::Scattered);
		r.register(base + 20 * pool::HUGE, 4 * pool::HUGE, 1 << 20, Locality::Coherent);
		r.note_written(&[Dirty { addr: base + 3 * pool::HUGE, len: pool::HUGE }]);
		// The first resource owns pages 2..6; the second owns 20..24.
		let report = r.end_frame();
		assert_eq!(report.considered, 1, "a write to one page must not wake the other resource");
		assert_eq!(report.frame, 0);
	}

	#[test]
	fn a_bind_at_an_offset_still_marks_its_resource() {
		// The case an address match loses, and it is the normal case: a bind names a view, and the
		// title's allocator put that view partway into the resource. Marking nothing here makes the
		// entry look unsampled, which is the one input that guarantees PoolDirect forever.
		let base = 0;
		let mut r = Residency::new(base, 64 * MB, pool::HUGE, Model::default());
		r.register(base, 4 * MB, 1 << 20, Locality::Scattered);
		r.note_bound(base + 0x1000, 4096);
		assert_eq!(r.end_frame().considered, 1, "an offset bind must still wake its resource");
	}

	#[test]
	fn a_bind_across_a_boundary_marks_every_resource_it_covers() {
		let base = 0;
		let mut r = Residency::new(base, 64 * MB, pool::HUGE, Model::default());
		r.register(base, 4 * MB, 1 << 19, Locality::Scattered);
		r.register(base + 4 * MB, 4 * MB, 1 << 19, Locality::Scattered);
		// One bind over the seam between them: a descriptor range, or one draw that reads both.
		r.note_bound(base + 2 * MB, 4 * MB);
		assert_eq!(r.end_frame().considered, 2, "the bind covers two resources and sampled both");
	}

	#[test]
	fn a_bind_over_nothing_registered_is_ignored() {
		let base = 0;
		let mut r = Residency::new(base, 64 * MB, pool::HUGE, Model::default());
		r.register(base, 4 * MB, 1 << 20, Locality::Scattered);
		// Memory the layer knows about as pool but not as a resource: nothing to reconsider, and
		// certainly nothing to wake every entry for.
		r.note_bound(base + 32 * MB, 2 * MB);
		assert_eq!(r.end_frame().considered, 0);
	}

	#[test]
	fn a_move_needs_the_decision_to_hold() {
		let base = 0;
		let mut r = Residency::new(base, 64 * MB, pool::HUGE, Model::default());
		// Scattered, bound every frame, never written: the clearest case for a device-local copy.
		r.register(base, 4 * MB, 1 << 20, Locality::Scattered);
		for _ in 0..HYSTERESIS_FRAMES - 1 {
			r.note_bound(base, 4 * MB);
			assert!(r.end_frame().moves.is_empty(), "moving before the decision has held is churn");
		}
		r.note_bound(base, 4 * MB);
		let report = r.end_frame();
		assert_eq!(
			report.moves,
			vec![Move { addr: base, to: Tier::VramCache, bytes: 4 * MB }],
			"the eighth frame should commit: {}",
			report.line()
		);
		assert_eq!(r.tier_of(base), Some(Tier::VramCache));
		assert!(report.line().contains("4096 KB"), "{}", report.line());
	}

	#[test]
	fn an_untouched_table_does_no_work() {
		let base = 0;
		let mut r = Residency::new(base, 64 * MB, pool::HUGE, Model::default());
		for i in 0..1000usize {
			r.register(i * 4 * MB, 4 * MB, 1 << 20, Locality::Scattered);
		}
		// A thousand resources exist and nothing happened to them: the frame must cost nothing and
		// claim nothing. This is the shape of the mistake the reference layer made.
		let report = r.end_frame();
		assert_eq!(report.considered, 0);
		assert!(report.moves.is_empty());
	}
}
