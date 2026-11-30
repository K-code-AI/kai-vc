//! Blocking watch versus `WP_ASYNC` plus a scan: which one can a frame afford?
//!
//! The blocking write-watch measured 20,461 ns per watched write, because the writer waits for
//! another thread to release it. `WP_ASYNC` asks the kernel to release the writer itself, and then
//! the question "what was written?" has to be answered by looking - a page that was write-protected
//! and no longer is has been written. This measures both sides of that trade on the same pool:
//!
//!   cargo build --offline --release --example async-scan -p watch
//!   sudo ./target/release/examples/async-scan-*        (userfaultfd needs the privilege)
//!
//! The answer decides whether the pool's watch costs per write or per frame.

use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use pool::{Pool, HUGE};

const UFFD_API: u64 = 0xAA;
const UFFDIO_REGISTER_MODE_WP: u64 = 1 << 1;
const UFFDIO_WRITEPROTECT_MODE_WP: u64 = 1 << 0;
/// From `linux/userfaultfd.h`. **The bit numbers are not the obvious ones** - `WP_ASYNC` is 1<<15
/// and `WP_UNPOPULATED` is 1<<13, and guessing 1<<4 and 1<<5 asks for `MISSING_HUGETLBFS` and
/// `MISSING_SHMEM` instead, which the kernel grants happily while leaving the write-protect in
/// blocking mode. That looked like a hang in the pool and was a wrong constant.
const UFFD_FEATURE_WP_UNPOPULATED: u64 = 1 << 13;
const UFFD_FEATURE_WP_ASYNC: u64 = 1 << 15;

const fn ioc(dir: u64, size: u64, nr: u64) -> u64 {
	(dir << 30) | (size << 16) | (0xAA << 8) | nr
}
const UFFDIO_API: u64 = ioc(3, 24, 63);
const UFFDIO_REGISTER: u64 = ioc(3, 32, 0);
const UFFDIO_WRITEPROTECT: u64 = ioc(3, 24, 6);

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct UffdioRange {
	start: u64,
	len: u64,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct UffdioApi {
	api: u64,
	features: u64,
	ioctls: u64,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct UffdioRegister {
	range: UffdioRange,
	mode: u64,
	ioctls: u64,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct UffdioWriteProtect {
	range: UffdioRange,
	mode: u64,
}

/// If we are still here `secs` from now, say so plainly and leave. A measurement that hangs
/// teaches nothing; one that prints the reason teaches everything.
fn watchdog(secs: f64, why: &'static str) {
	std::thread::spawn(move || {
		std::thread::sleep(Duration::from_secs_f64(secs));
		eprintln!("WATCHDOG: {why}");
		std::process::exit(4);
	});
}

fn mark(what: &str) {
	eprintln!("  ... {what}");
	io::stderr().flush().expect("stderr");
}

fn ioctl(fd: std::os::fd::RawFd, request: u64, arg: &mut impl Sized) -> io::Result<()> {
	let rc = unsafe { libc::ioctl(fd, request as libc::c_ulong, arg as *mut _ as *mut libc::c_void) };
	if rc != 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

/// The kernel's own answer to "is this page still write-protected", bit 57 of the page entry.
const PM_UFFD_WP: u64 = 1 << 57;
const PAGE: usize = 4096;

fn main() {
	let pages_2mb = 128usize;
	let written = 64usize;

	let fd = unsafe { libc::syscall(libc::SYS_userfaultfd, libc::O_CLOEXEC) };
	if fd < 0 {
		println!(
			"no userfaultfd ({:?}); run as root or with cap_sys_ptrace",
			io::Error::last_os_error()
		);
		return;
	}
	let fd: OwnedFd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
	let want_features = UFFD_FEATURE_WP_ASYNC | UFFD_FEATURE_WP_UNPOPULATED;
	let mut api = UffdioApi { api: UFFD_API, features: want_features, ioctls: 0 };
	if let Err(e) = ioctl(fd.as_raw_fd(), UFFDIO_API, &mut api) {
		println!("the kernel refused these features ({e}); nothing to compare");
		return;
	}
	// The kernel answers with the set it *offers*, whatever was asked, so this line proves
	// nothing by itself. The proof is the watchdog further down: a parked writer is a refusal.
	println!(
		"kernel offers {} of what we asked ({:#x} asked, {:#x} offered)",
		if api.features & want_features == want_features { "all" } else { "none" },
		want_features,
		api.features
	);

	mark("mapping the pool");
	let pool = Pool::map(pages_2mb * HUGE, Default::default()).expect("map");
	let mut reg = UffdioRegister {
		range: UffdioRange { start: pool.addr() as u64, len: pool.len() as u64 },
		mode: UFFDIO_REGISTER_MODE_WP,
		ioctls: 0,
	};
	mark("registering write-protect");
	ioctl(fd.as_raw_fd(), UFFDIO_REGISTER, &mut reg).expect("register");
	const MADV_POPULATE_WRITE: libc::c_int = 23;
	if unsafe { libc::madvise(pool.addr() as *mut libc::c_void, pool.len(), MADV_POPULATE_WRITE) }
		!= 0
	{
		unsafe { libc::memset(pool.host_pointer().cast(), 0, pool.len()) };
	}
	mark("populating");
	let mut arm = UffdioWriteProtect {
		range: UffdioRange { start: pool.addr() as u64, len: pool.len() as u64 },
		mode: UFFDIO_WRITEPROTECT_MODE_WP,
	};
	ioctl(fd.as_raw_fd(), UFFDIO_WRITEPROTECT, &mut arm).expect("arm");

	mark("arming");
	// Writing with WP_ASYNC must not stall: there is no monitor thread here to wake.
	let start = Instant::now();
	mark("writing, and this is where a parked writer would hang");
	watchdog(5.0, "the write-protect is NOT asynchronous: the writer was parked and nothing \
		resolved it. A pool watched this way deadlocks its writer, so the blocking monitor \
		thread is mandatory, not an optimisation.");
	for i in 0..written {
		unsafe { *((pool.addr() + i * HUGE) as *mut u8) = 1 };
	}
	let per_write = start.elapsed().as_nanos() as f64 / written as f64;

	// The scan, two ways. Pagemap is indexed by 4 KB pages, so a 2 MB page's entry sits 512
	// entries after the last one's: either one big read and sample it, or one read per page.
	mark("scanning pagemap");
	let entries = pool.len() / PAGE;
	let mut buf = vec![0u64; entries];
	let file = File::open("/proc/self/pagemap").expect("pagemap");
	let start = Instant::now();
	let got = unsafe {
		libc::pread(
			file.as_raw_fd(),
			buf.as_mut_ptr().cast(),
			entries * 8,
			(pool.addr() / PAGE) as i64 * 8,
		)
	};
	let one_read = start.elapsed();
	if got < 0 {
		println!("pread of pagemap failed: {}", io::Error::last_os_error());
		return;
	}
	let dirty_one_read = buf
		.chunks(HUGE / PAGE)
		.filter(|block| block[0] & (1 << 63) != 0 && block[0] & PM_UFFD_WP == 0)
		.count();

	let start = Instant::now();
	let mut dirty_each_read = 0usize;
	for i in 0..pages_2mb {
		let mut word = 0u64;
		let n = unsafe {
			libc::pread(
				file.as_raw_fd(),
				(&mut word as *mut u64).cast(),
				8,
				((pool.addr() + i * HUGE) / PAGE as usize) as i64 * 8,
			)
		};
		if n == 8 && word & (1 << 63) != 0 && word & PM_UFFD_WP == 0 {
			dirty_each_read += 1;
		}
	}
	let each_read = start.elapsed();

	println!(
		"{written} writes over {} MB: {:.0} ns each, no writer stalled",
		pages_2mb * 2,
		per_write
	);
	println!(
		"scan of {} 2 MB pages, one pread of {} KB: {:?} -> {} pages reported written",
		pages_2mb,
		entries * 8 / 1024,
		one_read,
		dirty_one_read
	);
	println!(
		"scan with one pread per page: {:?} -> {} pages reported written",
		each_read, dirty_each_read
	);

	// Re-arm and look again: the pages should read protected, which is what makes the next
	// frame's answer mean "written since the last frame".
	let mut again = UffdioWriteProtect {
		range: UffdioRange { start: pool.addr() as u64, len: pool.len() as u64 },
		mode: UFFDIO_WRITEPROTECT_MODE_WP,
	};
	ioctl(fd.as_raw_fd(), UFFDIO_WRITEPROTECT, &mut again).expect("re-arm");
	let start = Instant::now();
	let got = unsafe {
		libc::pread(
			file.as_raw_fd(),
			buf.as_mut_ptr().cast(),
			entries * 8,
			(pool.addr() / PAGE) as i64 * 8,
		)
	};
	let rescan = start.elapsed();
	let _ = got;
	let dirty_after_rearm = buf
		.chunks(HUGE / PAGE)
		.filter(|block| block[0] & (1 << 63) != 0 && block[0] & PM_UFFD_WP == 0)
		.count();
	println!(
		"after re-arming (pread {:?}): {} pages still reported written - the frame boundary works \
		 if this is 0",
		rescan, dirty_after_rearm
	);
	let frame = Duration::from_secs_f64(1.0 / 30.0);
	let scan_per_page = each_read.as_nanos() as f64 / pages_2mb as f64;
	println!(
		"per page: async write {:.0} ns, blocking write 20461 ns, scan {scan_per_page:.0} ns. \
		 A page written every frame is {:.0}x cheaper to scan than to watch, so scan the ranges a \
		 frame touches and leave the blocking watch for what is written rarely.",
		per_write,
		20_461.0 / scan_per_page
	);
	println!(
		"a whole 10 GB pool scanned this way would cost {:?} a frame - nobody scans the whole \
		 pool, which is the point",
		Duration::from_nanos((scan_per_page * 5120.0) as u64)
	);}
