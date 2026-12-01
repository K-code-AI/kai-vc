//! The unified memory pool.
//!
//! One range of host addresses. The title believes they are its own video memory; the card maps
//! the very same addresses through `VK_EXT_external_memory_host` and reads and writes them
//! without an upload. That is the whole idea, and everything else in this crate exists to keep it
//! true: the mapping lands where it is told to, it is backed by 2 MB pages so the watch over it
//! is affordable, and what the kernel actually gave us is reported rather than assumed.
//!
//! The measurements behind the constants in [`measured`] are in `docs/uma.md`, taken on this
//! machine with the spikes in `spike/`. They are the reason the residency rule in [`place`] is
//! drawn the way it is, and they are worth re-taking if this ever runs on other hardware.

use std::io;
use std::ptr::NonNull;

pub mod registry;
pub mod resources;

/// The granularity everything here is reasoned about in: a transparent huge page.
pub const HUGE: usize = 2 << 20;

/// Numbers measured on the RTX 5070 and driver 620.73.04, 2026-11-30. Kept in one place so a
/// decision that leans on one of them can be checked against its source.
pub mod measured {
    /// A write-protect fault on a 2 MB page, `spike/uma-faults.c`. 1.2% of a 30 fps frame.
    pub const FAULT_WP_2MB_NS: f64 = 4_011.0;
    /// A `SIGSEGV` handler resolving a 4 KB page. Also the per-fault floor for 4 KB watching.
    pub const FAULT_SEGV_4KB_NS: f64 = 2_295.0;
    /// Sampling our own RAM from a shader, texels read in order: 2.4x the cost of VRAM.
    pub const SAMPLE_POOL_COHERENT_MTEXEL_S: f64 = 2_240.0;
    /// The same texture with coordinates scrambled: 16x the cost of VRAM, about 1.4 GB/s.
    pub const SAMPLE_POOL_SCATTERED_MTEXEL_S: f64 = 340.0;
    /// Device-local, either tiling, either access pattern - VRAM does not care.
    pub const SAMPLE_VRAM_MTEXEL_S: f64 = 5_500.0;
    /// What the reference layer actually moved across the boundary per frame, and how fast:
    /// 115 MB at 1.39 GB/s, on a link with twenty times the room. Overhead-bound, not
    /// bandwidth-bound.
    pub const REFERENCE_MB_PER_FRAME: f64 = 115.0;
    pub const REFERENCE_EFFECTIVE_GB_S: f64 = 1.39;
}

/// How the card reads a resource, which decides where it may live. Access pattern comes first
/// and hotness second, because a cold texture read randomly still costs 16x.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Locality {
    /// Neighbouring reads touch neighbouring bytes: vertex and index streams, compute-style
    /// traversal, anything the card walks.
    Coherent,
    /// Coordinates arrive without relation to their neighbours' - the usual case for a texture
    /// sampled in screen space with a transform that scrambles them.
    Scattered,
}

/// Where a resource should live, and the sentence to put in the log so a reader can argue with it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Placement {
    pub pool: bool,
    pub reason: &'static str,
}

/// The residency rule.
///
/// If the CPU writes the resource at all, the pool wins outright: the alternative is the copy we
/// are here to delete, and the reference line's copies measured 1.39 GB/s against the pool's
/// coherent 9 GB/s. Otherwise the card is the only writer and reader, so scattered access keeps
/// the resource in VRAM - the pool would serve it at 340 Mtexel/s against VRAM's 5,500, and no
/// amount of heat makes that back.
pub fn place(locality: Locality, cpu_writes: bool) -> Placement {
    if cpu_writes {
        return Placement {
            pool: true,
            reason: "the CPU writes it; the alternative is a copy",
        };
    }
    match locality {
        Locality::Scattered => Placement {
            pool: false,
            reason: "scattered sampling costs 16x outside VRAM",
        },
        Locality::Coherent => Placement {
            pool: false,
            reason: "card-only and coherent: VRAM is free here, the pool is 2.4x",
        },
    }
}

/// Where to put the pool and how hard to insist on it.
#[derive(Clone, Copy, Debug)]
pub struct MapHint {
    /// The address the title expects. `None` lets the kernel choose, which is right for our own
    /// resources and wrong for the title's.
    pub at: Option<usize>,
    /// Take the range even if something is already mapped there. Off by default: displacing a
    /// mapping silently is how a layer ends up corrupting its own loader.
    pub force: bool,
    /// Ask for 2 MB pages as the mapping is made rather than afterwards.
    pub huge: bool,
}

impl Default for MapHint {
    fn default() -> Self {
        Self { at: None, force: false, huge: true }
    }
}

/// A range of our address space, 2 MB aligned, that the card can be pointed at.
pub struct Pool {
    /// What was handed to `mmap`, which for a kernel-chosen address is wider than what we use.
    base: NonNull<u8>,
    base_len: usize,
    /// The aligned range in use, which is what the card is given.
    addr: usize,
    len: usize,
}

unsafe impl Send for Pool {}
unsafe impl Sync for Pool {}

impl Pool {
    /// Map `len` bytes. Rounds up to 2 MB, because everything downstream reasons in whole pages.
    pub fn map(len: usize, hint: MapHint) -> io::Result<Pool> {
        if len == 0 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let len = len.next_multiple_of(HUGE);
        if let Some(at) = hint.at {
            if at % HUGE != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the title's addresses are 2 MB aligned; so must ours be",
                ));
            }
            let flags = if hint.force {
                libc::MAP_FIXED
            } else {
                libc::MAP_FIXED_NOREPLACE
            };
            let got = unsafe {
                libc::mmap(
                    at as *mut libc::c_void,
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    flags | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };
            if got == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            if got as usize != at {
                return Err(io::Error::other("the kernel moved a fixed mapping",
                ));
            }
            let pool = Pool {
                base: unsafe { NonNull::new_unchecked(got as *mut u8) },
                base_len: len,
                addr: at,
                len,
            };
            if hint.huge {
                pool.request_huge();
            }
            return Ok(pool);
        }

        // Ask for slack so the start can be aligned up, then use the aligned window inside it.
        // Trimming the slack with munmap would split the mapping and, with it, the promotion.
        let raw_len = len + HUGE;
        let raw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                raw_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if raw == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let addr = (raw as usize).next_multiple_of(HUGE);
        // Trim the slack. Leaving it would keep our range inside a wider VMA, which makes the
        // kernel's own accounting in smaps impossible to attribute to us - and a pool we cannot
        // measure is a pool we cannot trust to be backed the way we asked.
        unsafe {
            if addr > raw as usize {
                libc::munmap(raw, addr - raw as usize);
            }
            let end = raw as usize + raw_len;
            if addr + len < end {
                libc::munmap((addr + len) as *mut libc::c_void, end - (addr + len));
            }
        }
        let pool = Pool {
            base: unsafe { NonNull::new_unchecked(addr as *mut u8) },
            base_len: len,
            addr,
            len,
        };
        if hint.huge {
            pool.request_huge();
        }
        Ok(pool)
    }

    /// Ask the kernel to back this range with 2 MB pages. This is a request, not a purchase: the
    /// answer is in [`Pool::huge_bytes_in_place`], which reads the kernel's own count.
    ///
    /// No root, no sysctl, no capability: transparent huge pages for anonymous memory are
    /// available wherever `/sys/kernel/mm/transparent_hugepage/enabled` says `madvise` or
    /// `always`. A *shared* pool would be different - `shmem_enabled` is `never` on this machine,
    /// so a `memfd` gets 4 KB pages unless the system is changed - and that is one reason the card
    /// is pointed at this mapping rather than at a second view of it.
    /// Ask, and carry on either way. Seen once under memory pressure on this machine, `promote`
    /// failed with ENOMEM while the same request a moment later succeeded: a pool that refuses to
    /// start because the kernel is busy is worse than a pool that runs on 4 KB pages and says so.
    /// The number to watch is [`Pool::huge_bytes_in_place`], and the ordinary log should carry it.
    pub fn request_huge(&self) {
        if let Err(e) = self.promote() {
            eprintln!(
                "pool at {:#x}: 2 MB pages refused ({e}); running on 4 KB pages, where watching \
                 costs 512x more faults",
                self.addr
            );
        }
    }

    pub fn promote(&self) -> io::Result<()> {
        let rc = unsafe { libc::madvise(self.addr as *mut libc::c_void, self.len, libc::MADV_HUGEPAGE) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Hand the kernel pages now instead of faulting them in mid-frame. A 2 MB fault costs about
    /// 165 microseconds to fill, which is five frames' worth of the whole budget.
    pub fn populate(&self) -> io::Result<()> {
        const MADV_POPULATE_WRITE: libc::c_int = 23;
        let rc = unsafe {
            libc::madvise(self.addr as *mut libc::c_void, self.len, MADV_POPULATE_WRITE)
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// How many bytes of this range the kernel has actually backed with 2 MB pages. Read from
    /// `/proc/self/smaps`, because every assumption about promotion made without asking has been
    /// wrong at least once here.
    pub fn huge_bytes_in_place(&self) -> u64 {
        smaps_field(self.addr, "AnonHugePages:").unwrap_or(0)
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

    /// The address to hand to `VkImportMemoryHostPointerInfoEXT::pHostPointer`. The card is given
    /// this same address, not a copy of it, which is what makes the copies unnecessary.
    pub fn host_pointer(&self) -> *mut u8 {
        self.addr as *mut u8
    }

    /// A window inside the pool, as the title would address it.
    ///
    /// Takes `&mut self`, which is not the signature a first draft had: handing a `&mut [u8]` out of
    /// `&self` lets two callers hold overlapping mutable slices over the same mapping, which is
    /// undefined whatever the mapping is. The card is given `host_pointer`, an address rather than a
    /// slice, so nothing about sharing memory with the GPU needed the unsound shape.
    pub fn window(&mut self, at: usize, len: usize) -> Option<&mut [u8]> {
        if at.checked_add(len)? > self.len {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts_mut((self.addr + at) as *mut u8, len) })
    }
}

/// Worth reading in a log: the address the card was given, the size, and what the kernel actually
/// backed it with - the last of those has surprised us before.
impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool")
            .field("addr", &format_args!("{:#x}", self.addr))
            .field("mb", &(self.len >> 20))
            .field("huge_mb", &(self.huge_bytes_in_place() >> 20))
            .finish()
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.base.as_ptr() as *mut libc::c_void, self.base_len);
        }
    }
}

/// The two ends of a `/proc/self/smaps` VMA header, and only of one. Field lines contain spaces
/// as well, so a header is recognised by its first token being a hex range rather than by the
/// presence of a space - which is the mistake that made every read below report nothing.
/// Shared with the probe example rather than duplicated, because a second parser of the same
/// file is how the first one got it wrong.
pub fn vma_bounds(line: &str) -> Option<(usize, usize)> {
	let (range, _) = line.split_once(char::is_whitespace)?;
	let (a, b) = range.split_once('-')?;
	if !range.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
		return None;
	}
	Some((
		usize::from_str_radix(a, 16).ok()?,
		usize::from_str_radix(b, 16).ok()?,
	))
}

/// Read one `kB`-suffixed field out of the `/proc/self/smaps` entry covering `addr`.
fn smaps_field(addr: usize, field: &str) -> Option<u64> {
	let text = std::fs::read_to_string("/proc/self/smaps").ok()?;
	let mut inside = false;
	for line in text.lines() {
		if let Some((start, end)) = vma_bounds(line) {
			// Contain rather than equal: a range that does not begin on a VMA boundary still has
			// one entry whose count covers it, and an approximate number beats reporting none.
			inside = start <= addr && addr < end;
			continue;
		}
		if inside && let Some(rest) = line.strip_prefix(field) {
			return rest
				.trim()
				.strip_suffix("kB")
				.and_then(|n| n.trim().parse::<u64>().ok())
				.map(|kib| kib * 1024);
		}
	}
	None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_reads_and_writes() {
        let mut pool = Pool::map(4 * HUGE, MapHint::default()).expect("map");
        assert_eq!(pool.addr() % HUGE, 0, "the pool must be 2 MB aligned");
        assert_eq!(pool.len(), 4 * HUGE);
        let head = pool.window(0, 8).expect("head window");
        head.copy_from_slice(&0xdead_beef_c0ff_ee00u64.to_ne_bytes());
        let tail = pool.window(pool.len() - 8, 8).expect("tail window");
        tail.copy_from_slice(&0x0102_0304_0506_0708u64.to_ne_bytes());
        let head = pool.window(0, 8).expect("head again");
        assert_eq!(u64::from_ne_bytes(head.try_into().unwrap()), 0xdead_beef_c0ff_ee00);
    }

    #[test]
    fn refuses_to_displace_and_can_be_made_to() {
        let first = Pool::map(2 * HUGE, MapHint::default()).expect("first");
        let at = first.addr();
        let again = Pool::map(
            2 * HUGE,
            MapHint { at: Some(at), force: false, huge: false },
        );
        let err = again.expect_err("a fixed mapping over a live one must be refused");
        assert_eq!(err.raw_os_error(), Some(libc::EEXIST), "{err}");
        // The same request with force takes the range, which is what the title's own addresses
        // will need once something else has been placed there first.
        let forced = Pool::map(2 * HUGE, MapHint { at: Some(at), force: true, huge: false })
            .expect("forced map");
        assert_eq!(forced.addr(), at);
    }

    #[test]
    fn unaligned_requests_are_refused_rather_than_rounded() {
        let err = Pool::map(
            HUGE,
            MapHint { at: Some(HUGE + 4096), force: true, huge: false },
        )
        .expect_err("a title address that is not 2 MB aligned is a bug, not a rounding");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn windows_are_bounds_checked() {
        let mut pool = Pool::map(HUGE, MapHint::default()).expect("map");
        assert!(pool.window(pool.len(), 1).is_none());
        assert!(pool.window(pool.len() - 4, 8).is_none());
        assert_eq!(pool.window(0, pool.len()).map(|w| w.len()), Some(HUGE));
    }

    /// Promotion is asked for, not assumed: this records what the kernel gave and only insists the
    /// call worked, because a machine with THP set to `never` must still build and run - slower.
    #[test]
    fn promotion_is_reported_by_the_kernel() {
        let mut pool = Pool::map(8 * HUGE, MapHint { huge: false, ..MapHint::default() })
            .expect("map without promotion");
        pool.promote().expect("MADV_HUGEPAGE");
        pool.populate()
            .unwrap_or_else(|e| println!("MADV_POPULATE_WRITE refused ({e}); touching by hand"));
        for off in (0..pool.len()).step_by(HUGE) {
            pool.window(off, 1).expect("window")[0] = 1;
        }
        let huge = pool.huge_bytes_in_place();
        println!(
            "pool at {:#x}: {} of {} MB backed by 2 MB pages",
            pool.addr(),
            huge / HUGE as u64,
            pool.len() / HUGE
        );
        #[cfg(target_os = "linux")]
        assert!(huge > 0, "expected promotion on a machine with THP madvise");
    }

    #[test]
    fn residency_follows_access_pattern_first() {
        // Anything the CPU writes lives in the pool: the alternative is the copy we deleted.
        assert!(place(Locality::Scattered, true).pool);
        assert!(place(Locality::Coherent, true).pool);
        // Card-only data sampled without locality must not leave VRAM, however cold.
        assert!(!place(Locality::Scattered, false).pool);
        // Coherent and card-only stays in VRAM too: the pool is 2.4x there and buys nothing.
        assert!(!place(Locality::Coherent, false).pool);
    }
}
