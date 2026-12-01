//! Does the write-protect watch work over a **hugetlbfs-sized** pool, and does the pool stay huge?
//!
//! Last round's measurement left a hole in the design: registering an ordinary anonymous pool for
//! `UFFDIO_WRITEPROTECT` left the kernel with **no** transparent huge pages in the range (112 MB became 0). So
//! "we watch in 2 MB pages" was a statement about our arithmetic, not the kernel's. This asks the obvious next
//! question with the smallest thing that can answer it: map memory the kernel only ever hands out in 2 MB pages
//! — `MAP_HUGETLB` — and see whether the watch accepts it, whether a write is still reported, and whether the
//! pages are still 2 MB afterwards.
//!
//! Nothing here is the design. It is an experiment: the mapping is raw `mmap`, not `pool::Pool`, because the
//! answer decides whether `Pool` grows a hugetlb path at all.
//!
//! ```text
//! sudo sysctl -w vm.nr_hugepages=256           # 512 MiB; the machine had none
//! cargo run --offline --release --example hugetlb-watch -p watch
//! sudo setcap cap_sys_ptrace+ep target/release/examples/hugetlb-watch
//! ./target/release/examples/hugetlb-watch
//! sudo sysctl -w vm.nr_hugepages=0             # give it back
//! ```

use std::fs;
use watch::scan::Scan;

const HUGE: usize = 2 << 20;
const PAGES: usize = 32;
const LEN: usize = PAGES * HUGE;

/// The kernel's own count of what a range is made of, read from `smaps` rather than inferred.
///
/// `Private_Hugetlb:` is the field that matters here, and it is a trap that `Rss` reads 0 kB for a
/// hugetlb mapping that is fully resident: hugetlb pages are not counted in `Rss` on this kernel.: a hugetlb mapping is not counted in `AnonHugePages`, which is
/// transparent-huge-page territory, so reading only that field would report "0 huge pages" for a mapping that
/// is nothing but huge pages.
fn footprint(at: usize) -> String {
    let text = fs::read_to_string("/proc/self/smaps").unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let want = format!("{at:x}-");
    let Some(start) = lines.iter().position(|l| l.starts_with(&want)) else {
        return "mapping not found in smaps".to_string();
    };
    let mut out = String::new();
    for line in &lines[start + 1..] {
        // The next mapping's header is a hex range; that ends this one's fields.
        if line.contains('-') && line.split('-').next().is_some_and(|a| !a.is_empty() && a.chars().all(|c| c.is_ascii_hexdigit())) {
            break;
        }
        for field in ["Rss:", "AnonHugePages:", "Private_Hugetlb:", "KernelPageSize:"] {
            if let Some(rest) = line.strip_prefix(field) {
                out.push_str(&format!("{field}{}  ", rest.trim()));
            }
        }
    }
    if out.is_empty() { "no fields".to_string() } else { out }
}

fn main() {
    let total: i64 = fs::read_to_string("/proc/sys/vm/nr_hugepages")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    println!("vm.nr_hugepages = {total}");
    if total == 0 {
        println!("nothing reserved: `sudo sysctl -w vm.nr_hugepages=256` first, or this proves nothing");
        return;
    }

    // SAFETY: an anonymous hugetlb mapping, which the kernel serves only from the reserved pool and only in
    // huge pages. Length and address are huge-page multiples, as it requires.
    let at = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            LEN,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_HUGETLB,
            -1,
            0,
        )
    };
    if at == libc::MAP_FAILED {
        println!(
            "MAP_HUGETLB refused: {} — with {} pages reserved and this process holding most of the \
             machine's RAM, fragmentation is the usual reason",
            std::io::Error::last_os_error(),
            total
        );
        return;
    }
    let base = at as usize;
    println!("mapped {LEN} bytes of hugetlb at {base:#x} ({PAGES} x 2 MiB)");
    println!("  before any watch: {}", footprint(base));

    let scan = match Scan::new(base, LEN, HUGE) {
        Ok(scan) => {
            println!("  UFFDIO_REGISTER + arm over hugetlb: ok");
            scan
        }
        Err(e) => {
            println!("  UFFDIO_REGISTER + arm over hugetlb: REFUSED: {e}");
            println!("  after the attempt: {}", footprint(base));
            return;
        }
    };
    println!("  while watched: {}", footprint(base));

    // Write one byte in three separate huge pages, then ask what changed. The answer's *shape* is the
    // measurement: one range per page at 2 MiB granularity is the design's premise; anything in 4 KiB pieces
    // says the watch is still reasoning at the smaller size.
    for i in [0usize, 7, 23] {
        // SAFETY: inside the mapping, one page apart.
        unsafe { *((base + i * HUGE) as *mut u8) = 0x5a };
    }
    let dirty = scan.take(base, LEN).unwrap_or_default();
    let bytes: usize = dirty.iter().map(|d| d.len).sum();
    println!(
        "  wrote 3 huge pages, take() reported {} range(s), {} bytes, {:.0} MiB of that is huge-page sized",
        dirty.len(),
        bytes,
        bytes as f64 / (1 << 20) as f64
    );
    for d in dirty.iter().take(6) {
        println!("    +{} MiB, len {} bytes", (d.addr - base) >> 20, d.len);
    }
    let exact = {
        let mut got: Vec<usize> = dirty.iter().map(|d| (d.addr - base) / HUGE).collect();
        got.sort_unstable();
        got == vec![0, 7, 23] && dirty.iter().all(|d| d.len == HUGE)
    };
    println!(
        "  {} — reported exactly the three pages written, each 2 MiB wide",
        if exact { "EXACT" } else { "not exact" }
    );
    println!("  after the write and the take: {}", footprint(base));
}
