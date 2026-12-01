//! The scan-shaped watch: `WP_ASYNC` plus a question, instead of a fault and a thread.
//!
//! Measured (`cargo run --release --example async-scan -p watch`, as root): a watched write costs
//! 20,461 ns when the writer waits for a monitor thread and 7,285 ns when the kernel resolves it,
//! while asking whether one 2 MB page is still write-protected costs **308 ns**. Scanning a page is
//! sixty-odd times cheaper than taking one fault on it, so for anything the title rewrites every
//! frame the cheap question beats the precise notification.
//!
//! The asymmetry that shapes the API: this reports *ranges the caller asks about*, not events. That
//! is not a limitation to apologise for - it is what makes the cost proportional to what a frame
//! touched rather than to what exists, which is the mistake the reference layer made at 8,947
//! tracked steps a frame. Nobody scans a whole 10 GB pool; 1.6 ms a frame is the price of doing so.
//!
//! ## Two things this refuses to guess about
//!
//! Both are checked at construction, because getting them wrong is silent:
//!
//! - **Does the kernel expose the protection bit to us?** `/proc/self/pagemap` bit 57 is only
//!   filled in for a reader the kernel trusts, so an unprivileged process would read "not
//!   protected" for every page and see the whole pool as dirty, or as clean, forever.
//! - **Is the write-protect actually asynchronous?** `UFFDIO_API` answers with the features the
//!   kernel *offers*, whatever was asked, so the mask proves nothing. The check is to write a byte
//!   and see whether the writer comes back; if it does not, this is blocking mode and using it
//!   would deadlock whoever wrote first.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::os::fd::{AsRawFd, OwnedFd};
use std::time::Duration;

use crate::{
	UFFDIO_REGISTER, UFFDIO_REGISTER_MODE_WP, UFFDIO_WRITEPROTECT, UFFDIO_WRITEPROTECT_MODE_WP,
	UffdioRange, UffdioRegister, UffdioWriteProtect, ioctl, open_uffd_with, Dirty,
};

/// Bit 57 of a `/proc/self/pagemap` entry: the page carries a userfaultfd write-protect marker.
const PM_UFFD_WP: u64 = 1 << 57;
/// Bit 63: the entry describes a present page. A page that is not present was not written.
const PM_PRESENT: u64 = 1 << 63;
/// Feature bits, from `linux/userfaultfd.h` - which defines them in an enum, so grepping for
/// `#define` finds nothing and the values must be compiled out of the header to be seen. They are
/// *not* the low bits one might reach for: `WP_UNPOPULATED` is 1<<13, `WP_ASYNC` is 1<<15.
pub const FEATURE_WP_UNPOPULATED: u64 = 1 << 13;
pub const FEATURE_WP_ASYNC: u64 = 1 << 15;
const PAGE: usize = 4096;

/// A write-protected range whose dirtiness is read rather than reported.
pub struct Scan {
	uffd: OwnedFd,
	pagemap: File,
	addr: usize,
	len: usize,
	page: usize,
}

impl Scan {
	/// Write-protect `addr..addr+len` asynchronously.
	///
	/// Pages do not need to exist first: `WP_UNPOPULATED` lets the kernel mark absent pages too,
	/// which is what keeps a 10 GB pool from having to be made resident merely to be watched.
	pub fn new(addr: usize, len: usize, page: usize) -> io::Result<Scan> {
		if page == 0 || !page.is_power_of_two() || !addr.is_multiple_of(page) || len == 0 {
			return Err(io::Error::from_raw_os_error(libc::EINVAL));
		}
		let len = len.next_multiple_of(page);
		// One present page to check the report against. Without it the check below could pass by
		// finding an absent page, which proves nothing about whether the protection bit is visible.
		unsafe { *((addr as *mut u8).cast::<u8>()) = 0 };
		let uffd = open_uffd_with(FEATURE_WP_ASYNC | FEATURE_WP_UNPOPULATED)?;

		// **The order here is the whole trick, and it is not obvious.** A binary that carries
		// `cap_sys_ptrace` as a file capability is loaded `secureexec`, which makes the process
		// non-dumpable, which takes `/proc/self/pagemap` away from us — and the scan reads pagemap to see
		// the protection bit. So the two halves of this mechanism refuse each other: without the capability
		// the user fault descriptor cannot be opened, with it the pagemap cannot be read.
		//
		// Opening the descriptor first and asking for dumpability back afterwards keeps both, because the
		// descriptor is already ours and does not need the capability again. This is the self-acquired half
		// of the privilege: no sysctl flipped for the whole system, no setuid, nothing inherited.
		//
		// What it costs is stated plainly: a dumpable process can be ptraced by its own user, so a process
		// that holds `cap_sys_ptrace` and is also dumpable is one the same user can attach to. For a layer
		// whose threat model is a game and its own launcher, that is the trade being made; a distribution
		// would decide differently, and the alternative is the sysctl.
		//
		// Only attempted when we are not already dumpable, so an ordinary unprivileged run is untouched.
		if unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) } != 1 {
			// SAFETY: `PR_SET_DUMPABLE` with a one-argument value; the kernel's own semantics decide whether
			// it is allowed, and a refusal is not fatal — the pagemap read below will say so if it matters.
			unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 1, 0, 0, 0) };
		}

		let mut reg = UffdioRegister {
			range: UffdioRange { start: addr as u64, len: len as u64 },
			mode: UFFDIO_REGISTER_MODE_WP,
			ioctls: 0,
		};
		ioctl(uffd.as_raw_fd(), UFFDIO_REGISTER, &mut reg)
			.map_err(|e| io::Error::other(format!("register: {e}")))?;
		let scan = Scan {
			uffd,
			pagemap: File::open("/proc/self/pagemap")?,
			addr,
			len,
			page,
		};
		scan.arm(addr, len)?;
		scan.check_pagemap_shows_protection(addr)?;
		scan.check_asynchronous(addr + len - page)?;
		// The probe wrote to a page, so re-arm before anyone relies on the answer.
		scan.arm(addr, len)?;
		Ok(scan)
	}

	/// A scan over a [`pool::Pool`](pool::Pool), at the granularity the pool is reasoned in.
	pub fn over_pool(pool: &pool::Pool) -> io::Result<Scan> {
		Scan::new(pool.addr(), pool.len(), pool::HUGE)
	}

	pub fn addr(&self) -> usize {
		self.addr
	}

	pub fn len(&self) -> usize {
		self.len
	}

	pub fn is_empty(&self) -> bool {
		self.len == 0
	}

	/// Write-protect again, so the next answer means "written since now" and not "written since the
	/// pool began".
	pub fn arm(&self, addr: usize, len: usize) -> io::Result<()> {
		let mut again = UffdioWriteProtect {
			range: UffdioRange { start: addr as u64, len: len.next_multiple_of(self.page) as u64 },
			mode: UFFDIO_WRITEPROTECT_MODE_WP,
		};
		ioctl(self.uffd.as_raw_fd(), UFFDIO_WRITEPROTECT, &mut again)
	}

	/// Which pages of `addr..addr+len` were written. Cost is proportional to the range asked
	/// about, at roughly 300 ns a 2 MB page; asking about the whole pool is the way to make this
	/// expensive and should be a deliberate act, not an accident of an API.
	pub fn dirty(&self, addr: usize, len: usize) -> io::Result<Vec<Dirty>> {
		let start = addr.max(self.addr);
		let end = (addr + len).min(self.addr + self.len);
		if end <= start {
			return Ok(Vec::new());
		}
		let mut out: Vec<Dirty> = Vec::new();
		let mut at = start & !(self.page - 1);
		let mut word = 0u64;
		while at < end {
			if self.entry(at, &mut word)? {
				// Present and no longer protected: someone wrote to it. Absent pages were never
				// written; a page still protected is untouched.
				let written = word & PM_PRESENT != 0 && word & PM_UFFD_WP == 0;
				if written {
					match out.last_mut() {
						Some(last) if last.addr + last.len == at => last.len += self.page,
						_ => out.push(Dirty { addr: at, len: self.page }),
					}
				}
			}
			at += self.page;
		}
		Ok(out)
	}

	/// The frame-boundary operation: take what changed and re-protect in one call, so a caller
	/// cannot forget the second half and silently stop seeing writes.
	pub fn take(&self, addr: usize, len: usize) -> io::Result<Vec<Dirty>> {
		let changed = self.dirty(addr, len)?;
		self.arm(addr, len)?;
		Ok(changed)
	}

	fn entry(&self, at: usize, word: &mut u64) -> io::Result<bool> {
		let offset = (at / PAGE) as u64 * 8;
		let mut bytes = [0u8; 8];
		// read_at rather than seek-and-read: scanning takes &self, and a watch that could not be
		// shared between the threads that ask about it would be a watch nobody uses.
		match self.pagemap.read_at(&mut bytes, offset) {
			Ok(8) => {
				*word = u64::from_le_bytes(bytes);
				Ok(true)
			}
			Ok(_) => Ok(false),
			Err(e) if e.raw_os_error() == Some(libc::EIO) => Ok(false),
			Err(e) => Err(e),
		}
	}

	/// If the kernel will not tell us whether a page is protected, every answer this type gives is
	/// a fiction. Say so at construction, in a frame nobody has to wait for.
	fn check_pagemap_shows_protection(&self, addr: usize) -> io::Result<()> {
		let mut word = 0u64;
		if !self.entry(addr, &mut word)? {
			return Err(io::Error::other("pagemap has no entry for the range just armed"));
		}
		if word & PM_PRESENT == 0 {
			return Err(io::Error::other(
				"the page written to make the check is not present, so the check proves nothing",
			));
		}
		if word & PM_UFFD_WP == 0 {
			return Err(io::Error::other(format!(
				"pagemap does not show the write-protect bit on a page that was just armed \
				 (entry {word:#x}); an unprivileged reader sees every page as unprotected, which \
				 would make every answer from this type wrong rather than merely coarse",
			)));
		}
		Ok(())
	}

	/// Ask whether the write-protect is asynchronous by doing the one thing that differs: write a
	/// byte. In blocking mode the writer never returns, so the question is asked on another thread
	/// with a deadline, and the page is released afterwards so nothing stays stuck.
	fn check_asynchronous(&self, addr: usize) -> io::Result<()> {
		let raw = self.uffd.as_raw_fd();
		let (tx, rx) = std::sync::mpsc::channel();
		let writer = {
			let tx = tx.clone();
			std::thread::spawn(move || {
				unsafe { *((addr as *mut u8).cast::<u8>()) = 1 };
				let _ = tx.send(());
			})
		};
		match rx.recv_timeout(Duration::from_millis(200)) {
			Ok(()) => {
				let _ = writer.join();
				Ok(())
			}
			Err(_) => {
				// Release whoever is parked before reporting, so a refusal is not also a hang.
				let mut clear = UffdioWriteProtect {
					range: UffdioRange { start: (addr & !(PAGE - 1)) as u64, len: PAGE as u64 },
					mode: 0,
				};
				let _ = ioctl(raw, UFFDIO_WRITEPROTECT, &mut clear);
				let _ = writer.join();
				Err(io::Error::other(
					"the write-protect is blocking, not asynchronous: the kernel did not resolve \
					 the fault, so use the monitor-thread Watch instead of this",
				))
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use pool::{Pool, HUGE};

	#[test]
	fn the_scan_names_exactly_the_pages_written() {
		if let Err(e) = crate::available() {
			eprintln!("skipping: no privilege for userfaultfd ({e})");
			return;
		}
		let pool = Pool::map(8 * HUGE, Default::default()).expect("map");
		let scan = match Scan::over_pool(&pool) {
			Ok(s) => s,
			Err(e) => {
				eprintln!("skipping: {e}");
				return;
			}
		};
		unsafe {
			*((pool.addr() + 2 * HUGE) as *mut u8) = 1;
			*((pool.addr() + 5 * HUGE) as *mut u8) = 1;
		}
		assert_eq!(
			scan.dirty(pool.addr(), pool.len()).expect("dirty"),
			vec![
				Dirty { addr: pool.addr() + 2 * HUGE, len: HUGE },
				Dirty { addr: pool.addr() + 5 * HUGE, len: HUGE },
			]
		);
		// And taking them re-arms: the same question now has nothing to say.
		assert_eq!(scan.take(pool.addr(), pool.len()).expect("take").len(), 2);
		assert!(scan.dirty(pool.addr(), pool.len()).expect("dirty after re-arm").is_empty());
	}

	#[test]
	fn a_range_reports_only_its_own_pages() {
		if crate::available().is_err() {
			eprintln!("skipping: no privilege for userfaultfd");
			return;
		}
		let pool = Pool::map(8 * HUGE, Default::default()).expect("map");
		let scan = match Scan::over_pool(&pool) {
			Ok(s) => s,
			Err(e) => {
				eprintln!("skipping: {e}");
				return;
			}
		};
		unsafe {
			*((pool.addr()) as *mut u8) = 1;
			*((pool.addr() + 7 * HUGE) as *mut u8) = 1;
		}
		// Ask about the middle only: the writes at both ends are real but not this caller's.
		assert!(
			scan.dirty(pool.addr() + 2 * HUGE, 3 * HUGE)
				.expect("middle")
				.is_empty(),
			"a scan reported pages outside the range it was asked about"
		);
		assert_eq!(scan.dirty(pool.addr(), pool.len()).expect("whole").len(), 2);
	}
}
