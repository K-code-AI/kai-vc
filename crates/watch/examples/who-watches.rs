//! Can this process watch memory, and if not, *which step* says no?
//!
//! The sysctl is not the whole gate: creating the user fault descriptor also asks about `CAP_SYS_PTRACE`, and
//! a scan needs more than the descriptor — it reads `/proc/self/pagemap` to see the protection bit, and it
//! registers and arms a range. Each of those can refuse a process the previous one accepted, so this prints
//! them one at a time instead of reporting one error that stands for all of them.
//!
//! Run it twice to see the difference a capability makes:
//!
//! ```text
//! cargo build --offline --example who-watches -p watch
//! ./target/debug/examples/who-watches
//! sudo setcap cap_sys_ptrace+ep target/debug/examples/who-watches && ./target/debug/examples/who-watches
//! ```

use std::fs::File;
use watch::scan::Scan;

const HUGE: usize = 2 << 20;

fn step(what: &str, run: impl FnOnce() -> Result<String, std::io::Error>) {
    match run() {
        Ok(detail) => println!("  {what:<34} ok{detail}"),
        Err(e) => println!("  {what:<34} REFUSED: {e}"),
    }
}

fn main() {
    println!("uid {} / privileged-open {}", unsafe { libc::getuid() }, std::env::var("USER").unwrap_or_default());
    step("prctl(PR_SET_DUMPABLE, 1)", || {
        // A binary with file capabilities is `secureexec`, which makes the process non-dumpable, which makes
        // `/proc/self/pagemap` owned away from us. Asking for dumpable back is the self-acquired half of the
        // privilege: no sysctl, no setuid, no system-wide change.
        let got = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 1, 0, 0, 0) };
        if got == 0 { Ok(String::new()) } else { Err(std::io::Error::last_os_error()) }
    });
    step("open userfaultfd (WP, async)", || {
        watch::available().map(|_| String::new())
    });
    step("open /proc/self/pagemap", || {
        File::open("/proc/self/pagemap").map(|_| String::new())
    });

    // A mapping like the pool's: private, anonymous, 2 MiB aligned, one page touched so the protection bit
    // has somewhere to live.
    let len = 8 * HUGE;
    let at = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if at == libc::MAP_FAILED {
        println!("  mmap                                FAILED: {}", std::io::Error::last_os_error());
        return;
    }
    println!("  mmap {len} bytes                     at {at:p} (aligned {:})", (at as usize).is_multiple_of(HUGE));
    unsafe { *(at as *mut u8) = 0 };

    step("UFFDIO_REGISTER + arm the range", || {
        Scan::new(at as usize, len, HUGE).map(|_| String::new())
    });

    let scan = match Scan::new(at as usize, len, HUGE) {
        Ok(s) => s,
        Err(_) => return,
    };
    // Write one page and ask who wrote it: the question the whole design asks.
    unsafe { *((at as usize + 3 * HUGE) as *mut u8) = 7 };
    let dirty = scan.take(at as usize, len).unwrap_or_default();
    println!(
        "  write one page, then take()       {} dirty range(s){}",
        dirty.len(),
        dirty
            .iter()
            .map(|d| format!(" at +{} MiB (huge page {})", (d.addr - at as usize) >> 20, (d.addr - at as usize) / HUGE))
            .collect::<String>()
    );
}
