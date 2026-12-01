//! Write-watch: know *which* pages were written, without walking everything that exists.
//!
//! The reference layer spends 9.5 ms a frame flushing 8,947 tracked steps, 8,606 of which are
//! recorded as known to copy nothing. That is the cost of asking "has anything changed?" of every
//! resource. The pool asks a different question - the hardware answers when a write happens to a
//! range we said we care about - and the measured price is 4 microseconds per 2 MB page, about 1.2%
//! of a 30 fps frame, against the 0.2 ms a frame it works out to for the title's real traffic.
//!
//! This is the `userfaultfd` write-protect mechanism, in the shape the layer needs: hand it a range,
//! get page addresses out of it. The fallback for a process without the privilege is a `SIGSEGV`
//! handler, measured at 2,295 ns a fault - the same order, but delivered into every thread's signal
//! path instead of one monitor. [`Watch::available`] says which one this process can have.
//!
//! ## The privilege
//!
//! `vm.unprivileged_userfaultfd` is `0` on this machine, so creating the user fault descriptor
//! needs `CAP_SYS_PTRACE`. That is a reason to take the capability with `setcap`, not to relax the
//! sysctl for every process on the box.
//!
//! ## The definitions
//!
//! `libc` ships nothing for userfaultfd, so the structures and ioctl numbers below are transcribed
//! from `linux/userfaultfd.h`. The numbers are `_IOWR(0xAA, n, struct)` on x86-64: direction 3 in
//! bits 30-31, size in 16-29, type `0xAA` in 8-15, number in 0-7.

pub mod scan;

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

const UFFD_API: u64 = 0xAA;
const UFFD_EVENT_PAGEFAULT: u8 = 0x12;
const UFFD_PAGEFAULT_FLAG_WRITE: u64 = 1 << 0;
const UFFD_PAGEFAULT_FLAG_WP: u64 = 1 << 1;
pub(crate) const UFFDIO_REGISTER_MODE_WP: u64 = 1 << 1;
pub(crate) const UFFDIO_WRITEPROTECT_MODE_WP: u64 = 1 << 0;

/// `_IOWR`/`_IO` as the kernel computes them, so the numbers below are derived and not typed.
const fn ioc(dir: u64, size: u64, nr: u64) -> u64 {
	(dir << 30) | (size << 16) | (UFFDIO << 8) | nr
}

const UFFDIO: u64 = 0xAA;
/// The command numbers from `linux/userfaultfd.h`. They are *not* 0,1,2,3 in the order one might
/// guess - `UFFDIO_API` is 63 - and typing them by hand produced four wrong numbers and an
/// `EINVAL` from a first attempt that was otherwise correct. `spike/uffd-nums.c` prints the true
/// values from this machine's kernel header, and the test below compares them with these.
const NR_API: u64 = 63;
const NR_REGISTER: u64 = 0;
const NR_UNREGISTER: u64 = 1;
const NR_WRITEPROTECT: u64 = 6;

pub(crate) const UFFDIO_API: u64 = ioc(3, 24, NR_API);
pub(crate) const UFFDIO_REGISTER: u64 = ioc(3, 32, NR_REGISTER);
/// `_IOR`, not `_IO`: the kernel's header passes the range size, which is easy to get wrong and
/// returns nothing useful when you do.
pub(crate) const UFFDIO_UNREGISTER: u64 = ioc(2, 16, NR_UNREGISTER);
pub(crate) const UFFDIO_WRITEPROTECT: u64 = ioc(3, 24, NR_WRITEPROTECT);

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct UffdioRange {
	start: u64,
	len: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct UffdioApi {
	api: u64,
	features: u64,
	ioctls: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct UffdioRegister {
	range: UffdioRange,
	mode: u64,
	ioctls: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct UffdioWriteProtect {
	range: UffdioRange,
	mode: u64,
}

pub(crate) fn ioctl(fd: RawFd, request: u64, arg: &mut impl Sized) -> io::Result<()> {
	let rc = unsafe { libc::ioctl(fd, request as libc::c_ulong, arg as *mut _ as *mut libc::c_void) };
	if rc != 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

/// Open a user fault descriptor asking for `features`. Shared by [`Watch::new`], [`Watch::available`]
/// and [`scan::Scan`].
///
/// Note what the kernel hands back: `api.features` is the set the kernel *offers*, not the set it
/// granted from what we asked, so it cannot be used to confirm anything - see
/// [`scan::Scan::new`], which confirms by writing a byte instead.
pub(crate) fn open_uffd_with(features: u64) -> io::Result<OwnedFd> {
	// O_NONBLOCK is deliberate: the monitor polls with a timeout instead of spinning, and can
	// notice a shutdown without needing a signal to interrupt it.
	let fd = unsafe { libc::syscall(libc::SYS_userfaultfd, libc::O_CLOEXEC | libc::O_NONBLOCK) };
	if fd < 0 {
		return Err(io::Error::last_os_error());
	}
	let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
	let mut api = UffdioApi { api: UFFD_API, features, ioctls: 0 };
	ioctl(fd.as_raw_fd(), UFFDIO_API, &mut api)?;
	Ok(fd)
}

/// Open one asking for nothing in particular, which is all the blocking watch needs.
fn open_uffd() -> io::Result<OwnedFd> {
	open_uffd_with(0)
}

/// Can this process have the cheap watch at all? Checked by trying, because the answer is a
/// sysctl and a capability, and both are the sort of thing that changes between a dev box and a
/// deployed one without anyone saying so.
pub fn available() -> Result<(), io::Error> {
	open_uffd()?;
	Ok(())
}

/// A write-watch over a range of memory, with one thread taking the faults off the kernel's queue.
pub struct Watch {
	uffd: OwnedFd,
	addr: usize,
	len: usize,
	page: usize,
	dirty: Arc<Mutex<Vec<usize>>>,
	stop: Arc<AtomicBool>,
	monitor: Option<JoinHandle<()>>,
}

impl Watch {
	/// Write-protect `len` bytes at `addr`, rounding out to whole pages of size `page`.
	///
	/// Pages must exist to be write-protected: without `UFFD_FEATURE_WP_UNPOPULATED` the kernel
	/// can only protect present pages, so this populates the range first. `MADV_POPULATE_WRITE`
	/// does it in one call; where that is refused, the caller should have touched the range.
	pub fn new(addr: usize, len: usize, page: usize) -> io::Result<Watch> {
		if page == 0 || !page.is_power_of_two() || !addr.is_multiple_of(page) || len == 0 {
			return Err(io::Error::from_raw_os_error(libc::EINVAL));
		}
		let len = len.next_multiple_of(page);
		let uffd = open_uffd()?;

		// Register first, then make the pages present, then arm. Arm-before-register answers
		// ENOENT, which is not the error one expects from an ordering mistake and cost a cycle to
		// find; the C spike had the order right and the translation did not.
		let mut reg = UffdioRegister {
			range: UffdioRange { start: addr as u64, len: len as u64 },
			mode: UFFDIO_REGISTER_MODE_WP,
			ioctls: 0,
		};
		ioctl(uffd.as_raw_fd(), UFFDIO_REGISTER, &mut reg)
			.map_err(|e| io::Error::other(format!("register: {e}")))?;

		// Present pages, or the write-protect has nothing to attach to.
		const MADV_POPULATE_WRITE: libc::c_int = 23;
		if unsafe { libc::madvise(addr as *mut libc::c_void, len, MADV_POPULATE_WRITE) } != 0 {
			let why = io::Error::last_os_error();
			unsafe { libc::memset((addr as *mut u8).cast(), 0, len) };
			eprintln!("watch: populate refused ({why}); touched the range by hand instead");
		}

		let mut arm = UffdioWriteProtect {
			range: UffdioRange { start: addr as u64, len: len as u64 },
			mode: UFFDIO_WRITEPROTECT_MODE_WP,
		};
		ioctl(uffd.as_raw_fd(), UFFDIO_WRITEPROTECT, &mut arm)
			.map_err(|e| io::Error::other(format!("write-protect arm: {e}")))?;

		let dirty = Arc::new(Mutex::new(Vec::new()));
		let stop = Arc::new(AtomicBool::new(false));
		let raw = uffd.as_raw_fd();
		let monitor = {
			let dirty = Arc::clone(&dirty);
			let stop = Arc::clone(&stop);
			thread::spawn(move || monitor(raw, page, dirty, stop))
		};
		Ok(Watch {
			uffd,
			addr,
			len,
			page,
			dirty,
			stop,
			monitor: Some(monitor),
		})
	}

	/// Watch a whole [`Pool`], at the granularity the pool is reasoned in.
	pub fn over_pool(pool: &pool::Pool) -> io::Result<Watch> {
		Watch::new(pool.addr(), pool.len(), pool::HUGE)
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

	/// Take the pages written since the last call, as the addresses that begin them. Consecutive
	/// pages are coalesced: a caller invalidating a resource wants runs, not a list.
	pub fn drain(&self) -> Vec<Dirty> {
		let mut pages = std::mem::take(&mut *self.dirty.lock().expect("dirty lock"));
		pages.sort_unstable();
		pages.dedup();
		let mut out: Vec<Dirty> = Vec::with_capacity(pages.len());
		for p in pages {
			match out.last_mut() {
				Some(last) if last.addr + last.len == p => last.len += self.page,
				_ => out.push(Dirty { addr: p, len: self.page }),
			}
		}
		out
	}

	/// Re-protect a range. The kernel clears write-protect on a page as it resolves that page's
	/// fault, so a page reports once and then goes quiet; a caller that wants to keep watching -
	/// which is the whole point - asks again after it has acted on the report.
	pub fn arm(&self, addr: usize, len: usize) -> io::Result<()> {
		let mut again = UffdioWriteProtect {
			range: UffdioRange { start: addr as u64, len: len.next_multiple_of(self.page) as u64 },
			mode: UFFDIO_WRITEPROTECT_MODE_WP,
		};
		ioctl(self.uffd.as_raw_fd(), UFFDIO_WRITEPROTECT, &mut again)
	}

	/// Number of faults taken so far without removing them - the number to put in the frame log.
	pub fn pending(&self) -> usize {
		self.dirty.lock().expect("dirty lock").len()
	}
}

/// A run of written pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dirty {
	pub addr: usize,
	pub len: usize,
}

fn monitor(raw: RawFd, page: usize, dirty: Arc<Mutex<Vec<usize>>>, stop: Arc<AtomicBool>) {
	let mut buf = [0u8; 64];
	let mut pfd = libc::pollfd { fd: raw, events: libc::POLLIN, revents: 0 };
	while !stop.load(Ordering::Relaxed) {
		pfd.revents = 0;
		let ready = unsafe { libc::poll(&mut pfd, 1, 100) };
		if ready < 0 {
			let e = io::Error::last_os_error();
			if e.raw_os_error() == Some(libc::EINTR) {
				continue;
			}
			return;
		}
		if ready == 0 {
			continue;
		}
		loop {
			let n = unsafe { libc::read(raw, buf.as_mut_ptr().cast(), buf.len()) };
			if n <= 0 {
				break;
			}
			let got = n as usize;
			if got < 24 || buf[0] != UFFD_EVENT_PAGEFAULT {
				continue;
			}
			let flags = u64::from_le_bytes(buf[8..16].try_into().expect("8 bytes"));
			let address = usize::try_from(u64::from_le_bytes(buf[16..24].try_into().expect("8 bytes")))
				.unwrap_or(0);
			let at = address & !(page - 1);
			if flags & UFFD_PAGEFAULT_FLAG_WP != 0 {
				// Let the writer through. We report the write; we do not prevent it - the pool is
				// the authoritative copy and the card's view of it is what has to be revisited.
				let mut clear = UffdioWriteProtect {
					range: UffdioRange { start: at as u64, len: page as u64 },
					mode: 0,
				};
				if ioctl(raw, UFFDIO_WRITEPROTECT, &mut clear).is_err() {
					return;
				}
			} else if flags & UFFD_PAGEFAULT_FLAG_WRITE == 0 {
				// A read of a write-protected page is not something we asked for; report it the
				// same way rather than swallow it.
			}
			dirty.lock().expect("dirty lock").push(at);
		}
	}
}

impl Drop for Watch {
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Relaxed);
		if let Some(handle) = self.monitor.take() {
			let _ = handle.join();
		}
		let mut range = UffdioRange { start: self.addr as u64, len: self.len as u64 };
		let _ = ioctl(self.uffd.as_raw_fd(), UFFDIO_UNREGISTER, &mut range);
		// Dropping the descriptor wakes anything still faulted; the kernel unregisters on close.
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use pool::{Pool, HUGE};
	use std::time::{Duration, Instant};

	#[test]
	fn a_write_is_reported_by_address() {
		if let Err(e) = available() {
			eprintln!(
				"skipping: userfaultfd refused ({e}); run as root or with cap_sys_ptrace. \
				 vm.unprivileged_userfaultfd is the sysctl that says so."
			);
			return;
		}
		let pool = Pool::map(8 * HUGE, Default::default()).expect("map");
		let watch = Watch::over_pool(&pool).expect("write-watch over the pool");
		let target = pool.addr() + 3 * HUGE;
		unsafe {
			*(target as *mut u8) = 7;
		}
		let deadline = Instant::now() + Duration::from_secs(5);
		let mut seen = Vec::new();
		while Instant::now() < deadline {
			seen = watch.drain();
			if !seen.is_empty() {
				break;
			}
			thread::sleep(Duration::from_millis(2));
		}
		assert_eq!(seen, vec![Dirty { addr: target, len: HUGE }], "the write was not reported");
		// And the writer was allowed to proceed: the byte is ours, not a fault loop.
		assert_eq!(unsafe { *(target as *const u8) }, 7);
	}

	#[test]
	fn consecutive_pages_come_back_as_one_run() {
		if available().is_err() {
			eprintln!("skipping: no privilege for userfaultfd");
			return;
		}
		let pool = Pool::map(4 * HUGE, Default::default()).expect("map");
		let watch = Watch::over_pool(&pool).expect("watch");
		// Out of order, so the sorting is what is being tested as much as the coalescing.
		for i in [2usize, 0, 1] {
			unsafe { *((pool.addr() + i * HUGE) as *mut u8) = 1; }
		}
		let deadline = Instant::now() + Duration::from_secs(5);
		let mut runs = Vec::new();
		while Instant::now() < deadline {
			runs = watch.drain();
			if runs.len() == 1 && runs[0].len == 3 * HUGE {
				break;
			}
			thread::sleep(Duration::from_millis(2));
		}
		assert_eq!(runs, vec![Dirty { addr: pool.addr(), len: 3 * HUGE }]);
	}

	/// The transcription, checked against the machine rather than against my reading of a header.
	/// Values printed by `spike/uffd-nums.c` on kernel 6.18.60.
	#[test]
	fn ioctl_numbers_match_the_kernel_header() {
		assert_eq!(UFFDIO_API, 0xC018_AA3F);
		assert_eq!(UFFDIO_REGISTER, 0xC020_AA00);
		assert_eq!(UFFDIO_UNREGISTER, 0x8010_AA01);
		assert_eq!(UFFDIO_WRITEPROTECT, 0xC018_AA06);
	}

	#[test]
	fn nonsense_ranges_are_refused() {
		assert!(Watch::new(HUGE + 4096, HUGE, HUGE).is_err());
		assert!(Watch::new(HUGE, HUGE, 3).is_err());
		assert!(Watch::new(HUGE, 0, HUGE).is_err());
	}
}
