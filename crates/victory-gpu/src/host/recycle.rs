//! Buffers a list uses for one recording, taken again instead of made anew
//! (`VICTORY_BUFFER_POOL=1`; off by default).
//!
//! While a place streams in, a list's own buffers are made by the thousand:
//! its upload buffers (one per copy, [`super::HostList::upload`]) and the
//! card buffers its copies of title memory pass through
//! (`place.rs`, `between`). Each new one is made resident and waited for
//! until the card has it mapped ([`super::resident`], [`super::mapped`]),
//! and those waits queue in the system while it streams: about 11,000 of
//! each kind in a minute of the opening cutscene, 7.5 s of waiting on the
//! threads that record and submit (ScarlettPort run PW0, 2026-11-27).
//!
//! A buffer made here is kept, a reference of ours beside the list's. Once
//! ours is the only one left (the list was reset: its work on the card is
//! done) and has been for [`REST_MS`], it is handed out again, of the same
//! size class (quarter octaves from 64 KiB, up to [`LARGEST`]; see [`class`]).
//! Its bytes are what its last user left: only callers that
//! write all they read take one.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// Whether the recycler is on (`VICTORY_BUFFER_POOL=1`).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BUFFER_POOL").is_some_and(|v| v == "1"))
}

/// Milliseconds a buffer stays unheld before it is handed out again.
const REST_MS: u64 = 100;
/// Bigger buffers are made as before.
const LARGEST: u64 = 16 << 20;
/// Bytes kept of one kind at most; past that new buffers are not kept.
const MOST: u64 = 1 << 30;
/// Unheld this long: let go.
const IDLE_MS: u64 = 30_000;

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// [`super::Host::shared_buffer`]: system memory, CPU mapped.
    Shared = 0,
    /// [`super::Host::upload_buffer`].
    Upload = 1,
    /// [`super::Host::uav_buffer`]: the card's memory.
    Card = 2,
}

struct Kept {
    buffer: ID3D12Resource,
    data: usize,
    class: u64,
    /// When ours was found the only reference (0: held).
    unheld_since: u64,
}

// SAFETY: D3D12 resources are free-threaded; `data` is a mapping's address.
unsafe impl Send for Kept {}

struct Pool {
    kept: Vec<Kept>,
    bytes: u64,
}

static POOLS: [Mutex<Pool>; 3] = [const { Mutex::new(Pool { kept: Vec::new(), bytes: 0 }) }; 3];
/// Taken again, made (and kept), made and not kept, let go; per kind.
static COUNTS: [[AtomicU64; 4]; 3] = [const { [const { AtomicU64::new(0) }; 4] }; 3];

/// The size a buffer of `size` bytes is made with, or `None`: not recycled.
///
/// Quarter octaves, from kelvaroq's upload pool, rather than powers of two: a
/// class is never more than a quarter above what was asked, where the next
/// power of two could be nearly twice it. The pool holds [`MOST`] bytes in
/// total, so every slot wasted on the gap between a buffer and its class is a
/// buffer that cannot be kept - and a buffer not kept is one made anew, waited
/// for, and freed, which is the whole cost this module exists to avoid. A 68 KiB
/// copy used to hold a 128 KiB slot; it holds an 80 KiB one.
pub(crate) fn class(size: u64) -> Option<u64> {
    let b = size.max(1 << 16);
    (b <= LARGEST).then(|| {
        let top = 63 - b.leading_zeros();
        let step = 1u64 << top.saturating_sub(2);
        b.div_ceil(step).saturating_mul(step)
    })
}

/// A buffer of `class` bytes no one else holds, rested; with its mapping.
pub(crate) fn take(kind: Kind, class: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let now = super::now_ms();
    let mut pool = POOLS[kind as usize].lock().unwrap_or_else(|e| e.into_inner());
    let mut found = None;
    let mut gone = 0;
    let mut i = 0;
    while i < pool.kept.len() {
        let k = &mut pool.kept[i];
        if super::references(&k.buffer) > 1 {
            k.unheld_since = 0;
            i += 1;
            continue;
        }
        if k.unheld_since == 0 {
            k.unheld_since = now;
        } else if now - k.unheld_since >= IDLE_MS {
            let k = pool.kept.swap_remove(i);
            gone += k.class;
            COUNTS[kind as usize][3].fetch_add(1, Relaxed);
            continue;
        } else if found.is_none() && k.class == class && now - k.unheld_since >= REST_MS {
            k.unheld_since = 0;
            found = Some((k.buffer.clone(), k.data as *mut u8));
        }
        i += 1;
    }
    pool.bytes -= gone;
    drop(pool);
    if found.is_some() {
        let n = COUNTS[kind as usize][0].fetch_add(1, Relaxed) + 1;
        if n.is_power_of_two() && n >= 64 {
            say(kind);
        }
    }
    found
}

/// A buffer just made of `class` bytes: kept, if there is room.
pub(crate) fn keep(kind: Kind, class: u64, buffer: &ID3D12Resource, data: *mut u8) {
    let mut pool = POOLS[kind as usize].lock().unwrap_or_else(|e| e.into_inner());
    if pool.bytes + class > MOST {
        COUNTS[kind as usize][2].fetch_add(1, Relaxed);
        return;
    }
    pool.bytes += class;
    pool.kept.push(Kept { buffer: buffer.clone(), data: data as usize, class, unheld_since: 0 });
    COUNTS[kind as usize][1].fetch_add(1, Relaxed);
}

fn say(kind: Kind) {
    let c = &COUNTS[kind as usize];
    let pool = POOLS[kind as usize].lock().unwrap_or_else(|e| e.into_inner());
    tracing::info!(
        kind = ["shared", "upload", "card"][kind as usize],
        again = c[0].load(Relaxed),
        made = c[1].load(Relaxed),
        not_kept = c[2].load(Relaxed),
        let_go = c[3].load(Relaxed),
        kept = pool.kept.len(),
        kept_mb = pool.bytes >> 20,
        "a list's buffers taken again instead of made (VICTORY_BUFFER_POOL=1)"
    );
}

#[cfg(test)]
mod tests {
    use super::class;

    #[test]
    fn sizes_go_to_powers_of_two_from_64_kib() {
        assert_eq!(class(1), Some(1 << 16));
        assert_eq!(class(1 << 16), Some(1 << 16));
        assert_eq!(class((1 << 16) + 1), Some(1 << 17));
        assert_eq!(class(16 << 20), Some(16 << 20));
        assert_eq!(class((16 << 20) + 1), None);
    }
}

#[cfg(test)]
mod tests {
    use super::{LARGEST, class};

    /// A class is never below what was asked, never more than a quarter above
    /// it, and is its own class: a buffer is only kept again when its capacity
    /// is a class, so a class that moved on a second call would leave every
    /// buffer unkeepable and the pool empty.
    #[test]
    fn a_class_fits_and_stays_where_it_was() {
        let mut sizes: Vec<u64> = (1..400).map(|i| i * 1024).collect();
        sizes.extend((0..2000).map(|i| (1u64 << 16) + i * 7919));
        sizes.extend((0..25).map(|i| 1u64 << i));
        for s in sizes {
            let Some(c) = class(s) else { continue };
            assert!(c >= s, "{s} -> {c} is under what was asked");
            assert_eq!(class(c), Some(c), "{s} -> {c} is not its own class");
            if s >= 1 << 16 {
                assert!(c - s <= s / 4 + 1024, "{s} -> {c} wastes more than a quarter");
            }
        }
        assert_eq!(class(LARGEST), Some(LARGEST));
        assert_eq!(class(LARGEST + 1), None, "past the largest is not recycled");
    }
}
