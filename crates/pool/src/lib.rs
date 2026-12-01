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
    ///
    /// Ignored when [`MapHint::hugetlb`] is granted, because that memory needs no asking.
    pub huge: bool,
    /// Take the pool from the machine's **reserved** huge pages (`MAP_HUGETLB`) instead of persuading
    /// ordinary anonymous memory to be promoted.
    ///
    /// This is the difference between huge pages we can watch and huge pages we only assume. Measured
    /// 2026-12-01: registering an anonymous range for `UFFDIO_WRITEPROTECT` leaves the kernel with no
    /// transparent huge pages in it at all - 112 MB of `AnonHugePages` became 0 - while a `MAP_HUGETLB`
    /// range keeps `KernelPageSize: 2048 kB` through the same registration and reports writes one whole
    /// 2 MB page at a time. See `docs/uma.md`.
    ///
    /// Off by default because it is not ours to grant: it needs `vm.nr_hugepages` reserved before the
    /// process starts, which is a privileged installation step. Asked for and unavailable, `map` says so
    /// and falls back rather than failing, because a box with no reservation is a box we still run on.
    pub hugetlb: bool,
}

impl Default for MapHint {
    fn default() -> Self {
        Self { at: None, force: false, huge: true, hugetlb: false }
    }
}

/// How the pool's memory is backed, as the kernel made it rather than as we asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backing {
    /// Ordinary anonymous memory, asked afterwards to use transparent huge pages. The kernel may never
    /// give them, and a write-protect watch over such a range splits the ones it finds.
    AnonThp,
    /// Reserved huge pages, which stay 2 MB wide under the watch.
    Hugetlb,
}

impl Backing {
    pub fn label(self) -> &'static str {
        match self {
            Self::AnonThp => "anon+THP",
            Self::Hugetlb => "hugetlb",
        }
    }
}

/// Whether the machine has any huge pages reserved at all. Read fresh rather than cached, because it
/// is a sysctl someone can change between runs and it decides whether asking for
/// [`MapHint::hugetlb`] is a plan or a wish.
pub fn hugetlb_reserved() -> bool {
    std::fs::read_to_string("/proc/sys/vm/nr_hugepages")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .is_some_and(|n| n > 0)
}

/// Map `len` bytes with `flags | MAP_PRIVATE | MAP_ANONYMOUS`, taking the reserved huge pages first
/// when asked and falling back to ordinary anonymous memory with a printed reason.
///
/// The fallback is deliberate. Refusing to start on a box whose operator never ran the reservation
/// would make the layer unusable, and silently running on 4 KB pages would make it slow in a way
/// nobody could see; one line on stderr, once per pool, is the only honest option left.
///
/// # Safety
///
/// Passes `at` and `len` straight to `mmap`; the caller is responsible for the range being one it may
/// take and for `len` being a multiple of the huge page size when `hugetlb` is set.
unsafe fn map_backed(
    at: *mut libc::c_void,
    len: usize,
    flags: libc::c_int,
    hugetlb: bool,
) -> io::Result<(*mut libc::c_void, Backing)> {
    let prot = libc::PROT_READ | libc::PROT_WRITE;
    let anon = flags | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
    if hugetlb {
        let got = unsafe { libc::mmap(at, len, prot, anon | libc::MAP_HUGETLB, -1, 0) };
        if got != libc::MAP_FAILED {
            return Ok((got, Backing::Hugetlb));
        }
        eprintln!(
            "pool: reserved huge pages refused ({}); falling back to anonymous memory, where a \
             write-protect watch splits the huge pages it finds and reports in 4 KB pieces",
            io::Error::last_os_error()
        );
    }
    let got = unsafe { libc::mmap(at, len, prot, anon, -1, 0) };
    if got == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    Ok((got, Backing::AnonThp))
}

/// A range of our address space, 2 MB aligned, that the card can be pointed at.
pub struct Pool {
    /// What was handed to `mmap`, which for a kernel-chosen address is wider than what we use.
    base: NonNull<u8>,
    base_len: usize,
    /// The aligned range in use, which is what the card is given.
    addr: usize,
    len: usize,
    /// Which mapping we are holding: the reserved huge pages, or anonymous memory that may or may not
    /// have been promoted. Reported, never assumed - see [`Pool::backing`].
    backing: Backing,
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
            let (got, backing) =
                unsafe { map_backed(at as *mut libc::c_void, len, flags, hint.hugetlb)? };
            if got as usize != at {
                return Err(io::Error::other("the kernel moved a fixed mapping",
                ));
            }
            let pool = Pool {
                base: unsafe { NonNull::new_unchecked(got as *mut u8) },
                base_len: len,
                addr: at,
                len,
                backing,
            };
            // Only anonymous memory needs asking. `madvise(MADV_HUGEPAGE)` over a hugetlb mapping would
            // answer with an error that reads like our failure rather than as work never needed.
            if hint.huge && backing == Backing::AnonThp {
                pool.request_huge();
            }
            return Ok(pool);
        }

        // Ask for slack so the start can be aligned up, then use the aligned window inside it.
        // Trimming the slack with munmap would split the mapping and, with it, the promotion.
        let raw_len = len + HUGE;
        let (raw, backing) =
            unsafe { map_backed(std::ptr::null_mut(), raw_len, 0, hint.hugetlb)? };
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
            backing,
        };
        if hint.huge && backing == Backing::AnonThp {
            pool.request_huge();
        }
        Ok(pool)
    }

    /// Which backing the kernel gave us, which is not necessarily the one that was asked for.
    pub fn backing(&self) -> Backing {
        self.backing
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
    /// Bytes of this pool the kernel is backing with 2 MB pages, read from its own accounting.
    ///
    /// Two fields, because the two backings report in different places: transparent huge pages in
    /// `AnonHugePages`, reserved ones in `Private_Hugetlb`. Reading only the first - which is what this
    /// function did until 2026-12-01 - reports a hugetlb pool as having no huge pages at all. And note
    /// that `Rss` reads `0 kB` for a fully resident hugetlb mapping on this kernel, so RSS is not a
    /// substitute for either.
    pub fn huge_bytes_in_place(&self) -> u64 {
        let transparent = smaps_field(self.addr, "AnonHugePages:").unwrap_or(0);
        let private = smaps_field(self.addr, "Private_Hugetlb:").unwrap_or(0);
        let shared = smaps_field(self.addr, "Shared_Hugetlb:").unwrap_or(0);
        transparent + private + shared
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
            MapHint { at: Some(at), force: false, huge: false, hugetlb: false },
        );
        let err = again.expect_err("a fixed mapping over a live one must be refused");
        assert_eq!(err.raw_os_error(), Some(libc::EEXIST), "{err}");
        // The same request with force takes the range, which is what the title's own addresses
        // will need once something else has been placed there first.
        let forced = Pool::map(2 * HUGE, MapHint { at: Some(at), force: true, huge: false, hugetlb: false })
            .expect("forced map");
        assert_eq!(forced.addr(), at);
    }

    #[test]
    fn unaligned_requests_are_refused_rather_than_rounded() {
        let err = Pool::map(
            HUGE,
            MapHint { at: Some(HUGE + 4096), force: true, huge: false, hugetlb: false },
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

    /// The point of `hugetlb` is not that it works when the operator reserved pages - it does - but that
    /// the pool knows which of the two it is holding, because the write-protect watch behaves differently
    /// in each: one keeps its 2 MB pages, the other loses them.
    #[test]
    fn a_reserved_page_request_records_the_backing_actually_gotten() {
        let mut pool = Pool::map(4 * HUGE, MapHint { hugetlb: true, ..Default::default() })
            .expect("a pool is obtainable either way");
        assert_eq!(
            pool.backing(),
            if hugetlb_reserved() { Backing::Hugetlb } else { Backing::AnonThp },
            "the pool reports the mapping the kernel gave, not the one that was asked for"
        );
        // And either way it is memory we can use, which is why the fallback prints a warning instead of
        // returning an error: a box whose operator never ran the reservation is still a box we run on.
        pool.window(0, 8).expect("window").copy_from_slice(&0xabcd_ef01_2345_6789u64.to_ne_bytes());
        let back = pool.window(0, 8).expect("window again");
        assert_eq!(u64::from_ne_bytes(back.try_into().unwrap()), 0xabcd_ef01_2345_6789);
        assert_eq!(pool.backing().label(), if pool.backing() == Backing::Hugetlb { "hugetlb" } else { "anon+THP" });
    }

    /// The default must stay `AnonThp`: a layer that quietly consumed the machine's reserved huge pages
    /// without being asked would starve anything else that needs them, and the reservation is not ours.
    #[test]
    fn the_default_hint_does_not_take_reserved_huge_pages() {
        let pool = Pool::map(2 * HUGE, MapHint::default()).expect("map");
        assert_eq!(pool.backing(), Backing::AnonThp, "the default asks for nothing it has not been given");
    }

    /// The measurement from `docs/uma.md` that decided the design: a hugetlb pool, resident, counted.
    /// Run with `sudo sysctl -w vm.nr_hugepages=64` to exercise it; skipped, loudly, without one.
    #[test]
    fn reserved_pages_are_counted_as_huge_pages_by_the_kernel() {
        if !hugetlb_reserved() {
            eprintln!("skipping: vm.nr_hugepages is 0, so there is no reserved pool to map from");
            return;
        }
        let mut pool = Pool::map(4 * HUGE, MapHint { hugetlb: true, ..Default::default() }).expect("map");
        assert_eq!(pool.backing(), Backing::Hugetlb);
        assert_eq!(pool.huge_bytes_in_place(), 0, "untouched, nothing is resident yet");
        // Touch two of the four pages. The kernel's count moves by exactly two huge pages - which is
        // also the proof that `huge_bytes_in_place` reads `Private_Hugetlb` and not only the
        // transparent-page field, where a hugetlb mapping always reads 0.
        pool.window(0, 1).expect("first").copy_from_slice(&[1]);
        pool.window(2 * HUGE, 1).expect("third").copy_from_slice(&[2]);
        assert_eq!(
            pool.huge_bytes_in_place(),
            2 * HUGE as u64,
            "the kernel counts exactly the huge pages we touched"
        );
    }
}
