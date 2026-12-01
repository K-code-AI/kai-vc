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
use watch::{scan::Scan, Dirty};

/// What one frame cost and changed. This is the row the ordinary log writes.
/// The dimensions `xg` reads as textures: 2 is 1D and 3 is 2D, which is where the console puts them too.
const DIM_1D: u32 = 2;
const DIM_2D: u32 = 3;

/// What one [`Host::adopt`] did with the ledger's events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Adoption {
	/// Placements inside the pool, made known to residency.
	pub placed: usize,
	/// Releases seen. Not acted on — see [`Host::adopt`].
	pub released: usize,
	/// Placements at an address outside our pool.
	pub outside: usize,
	/// A footprint different from the one already recorded at that address. Residency keeps the first shape
	/// until forgetting is designed, so this count keeps the gap visible instead of silent.
	pub replaced: usize,
	/// The ledger had dropped events, so the live set was rescanned and `placed` may repeat work.
	pub rescanned: bool,
}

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
	/// Resources the title placed in the pool since the last frame, and made the layer's business by
	/// [`Host::adopt`]. Zero with a title that has created resources is not "nothing happened" — it means the
	/// seam is not wired, which is why it is printed rather than logged.
	pub placed: usize,
	/// Ranges the watch refused to answer, whose writes were counted without being seen. Non-zero means the
	/// dirty numbers on this line are a floor and not a measurement.
	pub unseen: usize,
	/// Whether the pool is being watched. Unwatched is a degraded mode, not a normal one, and it
	/// belongs in every line while it lasts.
	pub watched: bool,
}

impl std::fmt::Display for FrameLine {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			f,
			"frame {:>6}: host {:>7.1} us | bound {:>4} | placed {:>4} | dirty {:>4} pages {:>5} MB | \
			 moves {} ({:>4} KB) | considered {:>4} | not copied {:>6.1} MB | unseen {:>3} | watch {}",
			self.frame,
			self.host.as_secs_f64() * 1e6,
			self.bound,
			self.placed,
			self.dirty_pages,
			self.dirty_bytes / (1 << 20),
			self.moves,
			self.boundary_bytes / 1024,
			self.considered,
			self.not_copied as f64 / (1 << 20) as f64,
			self.unseen,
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
	/// Ranges the watch refused to answer. See [`Host::wrote_in_the_dark`].
	unseen: usize,
	/// Host bookkeeping accumulated across the frame, not just at its end: the scan happens where
	/// the card is told about a resource, so timing only `end_frame` would hide nearly all of it.
	host_work: Duration,
	/// Writes declared by callers while unwatched.
	declared: Vec<(usize, usize)>,
	/// What the title has placed where, as the seam last saw it: address to footprint. Kept so a different
	/// footprint arriving at a known address is counted rather than swallowed — see [`Adoption::replaced`].
	adopted: std::collections::HashMap<usize, usize>,
	/// Placements taken since the last frame, for the count in the line.
	placed: usize,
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
			adopted: std::collections::HashMap::new(),
			placed: 0,
			unseen: 0,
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

	/// Take what the title has placed since the last call and make residency aware of it.
	///
	/// This is the seam the design lives on: the title tells `device` an address and a description, the ledger
	/// remembers it, and here it becomes a residency entry — which is what lets the placement model, the write
	/// watch and the eventual import talk about the same resource instead of three guesses about the same bytes.
	///
	/// Whoever runs the frame calls it once, because the ledger's queue is bounded and this is what bounds it.
	/// Nothing here touches the card: adoption makes a resource *known*, and the import that would make it
	/// sampleable is still the next step.
	pub fn adopt(&mut self) -> Adoption {
		let start = Instant::now();
		let mut out = Adoption::default();
		let batch = device::placements::take_pending();
		if batch.missed {
			// Events were dropped because nobody drained them, so the events are not the truth. Reconcile
			// against what the ledger still holds — which recovers every live placement but not the releases,
			// because this layer does not forget residency entries yet.
			out.rescanned = true;
			for placement in device::placements::live() {
				if self.adopt_one(placement, &mut out) {
					out.placed += 1;
				}
			}
		}
		for (change, placement) in batch.events {
			match change {
				device::placements::Change::Placed => {
					if self.adopt_one(placement, &mut out) {
						out.placed += 1;
					}
				}
				// Counted, not acted on: forgetting a residency entry means unwinding the page coverage that
				// points at it, and deciding what a released resource's pages mean is a change to that model
				// rather than something to do in passing here.
				device::placements::Change::Released => out.released += 1,
			}
		}
		self.placed += out.placed;
		self.host_work += start.elapsed();
		out
	}

	/// One placement into residency. Returns whether the address was ours at all.
	fn adopt_one(&mut self, p: device::placements::Placement, out: &mut Adoption) -> bool {
		let addr = p.address as usize;
		let inside = addr >= self.pool.addr() && addr < self.pool.addr() + self.pool.len();
		if !inside {
			// The title placed a resource outside the pool we were told to own. Counted rather than assumed to
			// be our bug: it may be memory that was never ours to sample, and the count is what tells those two
			// cases apart in a log.
			out.outside += 1;
			return false;
		}
		if self.adopted.get(&addr).is_some_and(|known| *known != p.footprint) {
			out.replaced += 1;
		}
		self.adopted.insert(addr, p.footprint);
		// Mip-zero texels as the sampling proxy, and the locality the shape implies: a texture is sampled at
		// coordinates arriving in screen order, which is `Scattered`; anything else — a buffer, a shape we do
		// not read — is walked, which is `Coherent`. Overestimating a mipped texture's texels biases the model
		// toward a device-local copy, which is the behaviour we already know how to pay for.
		let texture = p.dimension == DIM_1D || p.dimension == DIM_2D;
		let texels = if texture { (p.width as usize).saturating_mul(p.height.max(1) as usize) } else { 0 };
		let locality = if texture { Locality::Scattered } else { Locality::Coherent };
		self.resident.register(addr, p.footprint, texels, locality);
		true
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
			// A refused scan is not a clean range: it goes to `wrote_in_the_dark`, which counts the whole
			// range as written. What was here was `unwrap_or_default()`.
			let dirty = match scan.take(addr, len) {
				Ok(dirty) => dirty,
				Err(why) => {
					self.wrote_in_the_dark(addr, len, tier, &why);
					Vec::new()
				}
			};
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

	/// A range the watch could not be asked about, reported as written rather than as clean.
	///
	/// What this file did before was `unwrap_or_default()`, which turns an ioctl failure into "nothing was
	/// written here". For a resource the card samples in place that is harmless — there is no copy to go
	/// stale. For one promoted to a device-local copy it is the silent failure the reference line also had
	/// to fix: the CPU writes, the copy is never refreshed, and the picture keeps the old bytes with no log
	/// line anywhere saying so. Understating a write buys a wrong image; overstating one buys a copy nobody
	/// needed. That trade is not close, so the whole range is marked written, counted, and the first refusal
	/// says out loud why the dirty numbers from here on are a floor rather than a measurement.
	///
	/// The same shape as Victory's #2455, "a page whose alias cannot be guarded stays changed": where a
	/// guard could not be placed, the page stays in the changed set instead of leaving it.
	fn wrote_in_the_dark(&mut self, addr: usize, len: usize, tier: Option<Tier>, why: &io::Error) {
		if self.unseen == 0 {
			eprintln!(
				"host: the watch refused a range ({why}); every range it cannot answer is now counted as written"
			);
		}
		self.unseen += 1;
		self.dirty_pages += len / HUGE;
		self.dirty_bytes += len;
		self.credit(tier, len);
		self.resident.note_written(&[Dirty { addr, len }]);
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
			placed: std::mem::take(&mut self.placed),
			unseen: std::mem::take(&mut self.unseen),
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

	/// The ledger is one index shared by every test in this binary, and `adopt` drains whatever is on it, so the
	/// tests that place and adopt take turns. Without this a count includes someone else's resource, which is a
	/// wrong test rather than a wrong layer — the same reason the ledger's own observer tests do it.
	static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

	/// Place a resource the way the title does: through the device's own slot, with an address and a description.
	/// Nothing in these tests reaches into the ledger directly, because that is not how a placement happens and a
	/// test that bypasses the entry point proves the wiring that does not exist.
	fn place_at(address: usize, width: u64, height: u32) -> *mut std::ffi::c_void {
		let desc = xg::ResourceDesc {
			dimension: 3,
			width,
			height,
			mips: 1,
			format: 28,
			layout: 1,
			..Default::default()
		};
		let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
		// SAFETY: `DEVICE` is the device this layer would hand the title, the description is a value we own for
		// the call, and `out` is a live pointer for the object the call promises to write.
		let hr = unsafe {
			device::resource::create_placed_resource_at_address(
				&device::DEVICE,
				address as u64,
				&desc,
				1,
				std::ptr::null(),
				&device::resource::IID_RESOURCE,
				&mut out,
			)
		};
		assert_eq!(hr, 0, "a resource at an address the pool owns is created");
		assert!(!out.is_null());
		out
	}

	/// Let go the way the title does: slot 2 of the object's own table.
	unsafe fn release(object: *mut std::ffi::c_void) {
		// SAFETY: the object came from our own create path, so its first word is a table whose third slot is the
		// release that reclaims it.
		unsafe {
			let table = *(object as *const *const *const ());
			let release = std::mem::transmute::<
				*const (),
				unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
			>(*table.add(2));
			release(object);
		}
	}

	#[test]
	fn a_resource_the_title_places_becomes_something_the_placement_model_knows() {
		let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
		let mut host = Host::map(8 * HUGE, Model::default()).expect("map");
		let at = host.pool().addr() + 2 * HUGE;
		drop(device::placements::take_pending());
		let object = place_at(at, 256, 256);

		let adoption = host.adopt();
		assert_eq!(adoption.placed, 1, "the placement crossed the seam");
		assert_eq!(adoption.outside, 0);
		assert_eq!(
			host.resident.tier_of(at),
			Some(Tier::PoolDirect),
			"and residency has an opinion about it, which is what the import will act on"
		);

		unsafe { release(object) };
		let after = host.adopt();
		assert_eq!(after.released, 1, "the release arrives too, through the object's own slot");
		assert_eq!(host.resident.tier_of(at), Some(Tier::PoolDirect), "and is not acted on yet, by design");
	}

	#[test]
	fn a_placement_outside_the_pool_is_counted_and_left_alone() {
		let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
		let mut host = Host::map(8 * HUGE, Model::default()).expect("map");
		// An address past the end. Nothing is written there: the create path records and sizes, it does not
		// touch the memory, which is why an unmapped address is a legitimate thing to test.
		let at = host.pool().addr() + host.pool().len() + 4 * HUGE;
		drop(device::placements::take_pending());
		let object = place_at(at, 64, 64);

		let adoption = host.adopt();
		assert_eq!(adoption.outside, 1, "the title placed it somewhere we were not told to own");
		assert_eq!(adoption.placed, 0, "and we do not claim a resource that is not ours");
		assert_eq!(host.resident.tier_of(at), None, "so the model knows nothing about it, rather than guessing");
		unsafe { release(object) };
	}

	#[test]
	fn a_different_footprint_at_a_known_address_is_reported_rather_than_swallowed() {
		let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
		let mut host = Host::map(8 * HUGE, Model::default()).expect("map");
		let at = host.pool().addr() + 4 * HUGE;
		drop(device::placements::take_pending());
		let first = place_at(at, 256, 256);
		assert_eq!(host.adopt().placed, 1);
		let second = place_at(at, 128, 128);
		let adoption = host.adopt();
		assert_eq!(adoption.replaced, 1, "the address is reused for something a different size");
		assert_eq!(adoption.placed, 1, "and the newest placement is the one we count");
		unsafe { release(first) };
		unsafe { release(second) };
		host.adopt();
	}

	#[test]
	fn the_frame_line_says_when_the_title_placed_anything() {
		let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
		let mut host = Host::map(8 * HUGE, Model::default()).expect("map");
		let at = host.pool().addr() + HUGE;
		drop(device::placements::take_pending());
		let object = place_at(at, 64, 64);
		host.adopt();
		let line = host.end_frame();
		assert_eq!(line.placed, 1, "printed, because a silent zero would look like a title that creates nothing");
		assert_eq!(host.end_frame().placed, 0, "and it belongs to one frame");
		let shown = line.to_string();
		assert!(shown.contains("placed    1"), "the line reads: {shown}");
		unsafe { release(object) };
	}

	#[test]
	fn an_empty_ledger_costs_nothing_and_claims_nothing() {
		let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
		let mut host = Host::map(8 * HUGE, Model::default()).expect("map");
		drop(device::placements::take_pending());
		let adoption = host.adopt();
		assert_eq!(adoption, Adoption::default(), "a frame with no placements adopts nothing");
		assert!(!adoption.rescanned);
	}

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
	fn a_range_the_watch_could_not_answer_is_counted_as_written() {
		let mut host = Host::map(8 * HUGE, Model::default()).expect("map");
		let base = host.pool().addr();
		host.register(base, 4 * HUGE, 1 << 20, Locality::Scattered);
		let tier = host.resident.tier_of(base);
		// The refusal path, reached the only way a test can reach it without breaking the kernel: the
		// helper that a refused scan calls. The claim under test is that a range nobody could ask about
		// is counted as written, not as clean.
		host.wrote_in_the_dark(base, 2 * HUGE, tier, &io::Error::from_raw_os_error(1));
		let line = host.end_frame();
		assert_eq!(line.unseen, 1, "the line says one range was guessed");
		assert_eq!(line.dirty_bytes, 2 * HUGE, "the whole range counts, not the part we might have seen");
		assert_eq!(line.not_copied, 2 * HUGE, "and a resource sampled in place still crosses nothing");
		assert_eq!(host.end_frame().unseen, 0, "the count belongs to one frame");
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
