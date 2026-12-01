//! What the title has placed where, kept so the rest of the layer can ask.
//!
//! A resource at an address is only useful to us if the parts that make decisions — residency, the write watch,
//! and eventually the import that gives the card a view — can find out about it. The title tells us about its
//! placements through [`crate::resource::create_placed_resource_at_address`] and nothing else; if we drop that
//! fact into the object and nowhere else, the first thing the host does is guess.
//!
//! So the fact is recorded here at creation and withdrawn at release, which is the only lifetime that matters: a
//! `Resource`'s box is reclaimed by slot 2 of its table, and the entry goes with it. Nothing in this module owns
//! memory or decides anything about it — it is an index, and the answer it gives is the title's own number plus
//! what `xg` could compute.
//!
//! ## What an entry does not claim
//!
//! `footprint` is what [`xg::linear_allocation`] said at creation. Where that could not size the description — a
//! swizzle we treat as opaque, a dimension we have not seen spelled, a format with no size — the entry records
//! zero, and a zero footprint is a range nobody should import: it is not an empty resource, it is an unsized one.
//! The distinction is kept visible rather than papered over with a guess, because a wrong size here becomes the
//! card reading past the end of what the title allocated.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// One placement: the address the title chose and what we think it occupies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    /// The address the title placed the resource at, in the pool.
    pub address: u64,
    /// Bytes, as `xg` sized them. Zero means unsized, not empty — see the module note.
    pub footprint: usize,
    /// The description's dimension, format and shape, carried so a reader can tell a buffer from a texture and
    /// a linear one from a swizzle without holding the resource.
    pub dimension: u32,
    pub format: u32,
    pub width: u64,
    pub height: u32,
    pub mips: u16,
    pub layout: u32,
}

/// How many events the ledger holds for a reader that has not come back for them. Four thousand is a frame's
/// worth of resource creation with room to spare; the point of a bound is not to tune it but to make the failure
/// finite — a layer that buffers events for a host that never drains them is a layer that grows without end.
const MAX_PENDING: usize = 4096;

/// What a reader takes from the ledger: the events since it last asked, and whether any were dropped.
#[derive(Clone, Debug, Default)]
pub struct Batch {
    pub events: Vec<(Change, Placement)>,
    /// Events were discarded because nobody drained them. A reader that sees this must reconcile against
    /// [`live`] rather than trust `events`, because the missing ones could have been anything.
    pub missed: bool,
}

/// A change to the index, handed to whoever installed an observer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// The title placed a resource; the entry is already in the index when this is delivered.
    Placed,
    /// The title let go of the last reference; the entry is already gone when this is delivered.
    Released,
}

/// What an observer receives. Plain data, no borrow: an observer that runs while the title is releasing a
/// resource must not be handed anything that outlives the callback.
pub type Observer = fn(Change, Placement);

/// The index and its observers, under one lock — but the observers are called **after** the guard is dropped.
///
/// Notifying under the lock would be tidier — an observer could never see a state the index does not have — and
/// it would be a hang waiting to happen: the callback runs inside the title's own `CreatePlacedResourceX1`, and
/// an observer that asked the ledger anything (`at`, `live`) would deadlock its own thread with the ledger locked
/// and the title waiting. A host that wants to act on a placement has to look it up. So the entry is written, the
/// guard released, and the observer called with a copy of what changed; what an observer might then see is another
/// thread's change as well, which is normal in a multithreaded title and beats a frozen one.
struct Ledger {
    live: BTreeMap<u64, Placement>,
    /// Events waiting for a reader — see [`take_pending`]. A queue rather than a counter, because a placement the
    /// host never heard about is a resource the card cannot sample and no log can recover afterwards.
    pending: std::collections::VecDeque<(Change, Placement)>,
    /// Set once `pending` overflowed. Sticky until a reader takes it, so a single dropped event cannot be missed
    /// because it happened to be followed by a thousand kept ones.
    missed: bool,
    observers: Vec<Observer>,
    /// Placements that landed on an address already in use. Not an error — a title recycling an address after
    /// releasing is normal — but a title that does it without releasing first is overwriting a live resource,
    /// and the count is how that shows up in a log without a per-case print.
    collisions: AtomicU64,
}

impl Ledger {
    fn new() -> Self {
        Self {
            live: BTreeMap::new(),
            pending: std::collections::VecDeque::new(),
            missed: false,
            observers: Vec::new(),
            collisions: AtomicU64::new(0),
        }
    }
}

static LEDGER: OnceLock<Mutex<Ledger>> = OnceLock::new();

fn ledger() -> &'static Mutex<Ledger> {
    LEDGER.get_or_init(|| Mutex::new(Ledger::new()))
}

/// Record a placement and tell the observers. Returns the entry that was there before, if any.
pub(crate) fn record(placement: Placement) -> Option<Placement> {
    let (previous, observers) = {
        let mut guard = ledger().lock().unwrap_or_else(|p| p.into_inner());
        let previous = guard.live.insert(placement.address, placement);
        if previous.is_some() {
            guard.collisions.fetch_add(1, Ordering::Relaxed);
        }
        queue(&mut guard, Change::Placed, placement);
        (previous, guard.observers.clone())
    };
    for observe in observers {
        observe(Change::Placed, placement);
    }
    previous
}

/// Withdraw a placement and tell the observers. `None` means it was not in the index, which can only mean the
/// resource was never created through the entry point that records — see the note on [`at`].
pub(crate) fn withdraw(address: u64) -> Option<Placement> {
    let (gone, observers) = {
        let mut guard = ledger().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(p) = guard.live.get(&address).copied() {
            queue(&mut guard, Change::Released, p);
        }
        (guard.live.remove(&address), guard.observers.clone())
    };
    if let Some(placement) = gone {
        for observe in observers {
            observe(Change::Released, placement);
        }
    }
    gone
}

/// Put an event on the queue, oldest-first, and mark the batch as lossy if there was nowhere to put it.
fn queue(guard: &mut Ledger, change: Change, placement: Placement) {
    if guard.pending.len() >= MAX_PENDING {
        guard.pending.pop_front();
        guard.missed = true;
    }
    guard.pending.push_back((change, placement));
}

/// Take the events since the last call. The reader — today the host, once per frame — is what bounds the queue;
/// see [`Batch::missed`] for what a reader must do when it finds events were dropped.
pub fn take_pending() -> Batch {
    let mut guard = ledger().lock().unwrap_or_else(|p| p.into_inner());
    let missed = guard.missed;
    guard.missed = false;
    Batch { events: guard.pending.drain(..).collect(), missed }
}

/// The placement covering `address`, exactly — the address the title used, not any address inside it.
///
/// The index is keyed by the address the title gave, so asking about a byte in the middle of a resource answers
/// nothing. That is deliberate: a lookup by containment would need the sizes to be right, and the sizes are the
/// thing this layer is least certain about. Finding out whether an address is *known* is the question that can be
/// answered honestly today; containment is a search the host can do over [`live`] once the sizes are trustworthy.
pub fn at(address: u64) -> Option<Placement> {
    let guard = ledger().lock().unwrap_or_else(|p| p.into_inner());
    guard.live.get(&address).copied()
}

/// Every live placement, in address order.
pub fn live() -> Vec<Placement> {
    let guard = ledger().lock().unwrap_or_else(|p| p.into_inner());
    guard.live.values().copied().collect()
}

/// Install an observer, or clear them with `None`. An observer is called after the index has been updated and
/// after the lock is released, so it may ask the ledger about the placement it was told about; it receives a copy
/// either way, so nothing it holds can outlive the call.
pub fn observe(observer: Option<Observer>) {
    let mut guard = ledger().lock().unwrap_or_else(|p| p.into_inner());
    guard.observers = match observer {
        Some(observe) => {
            let mut both = guard.observers.clone();
            if !both.contains(&observe) {
                both.push(observe);
            }
            both
        }
        None => Vec::new(),
    };
}

/// Times one address was recorded over another. The count is the measurement; the individual cases are what a log
/// would have to recite.
pub fn collisions() -> u64 {
    ledger().lock().unwrap_or_else(|p| p.into_inner()).collisions.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Addresses unique to this process run, so parallel tests never contend for the same entry.
    fn next_address() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(0x0000_7000_0000_0000);
        NEXT.fetch_add(0x0000_0000_0100_0000, Ordering::Relaxed)
    }

    /// The observer list is one global list and `observe(None)` clears all of it, so the two tests that install
    /// one take turns — the same reason the page-pool tests do. Without this, one test's install lands inside
    /// another's window and its callback writes into the other's log: a real failure of the test, not of the
    /// ledger, which is exactly what happened when these two first ran side by side.
    ///
    /// **Taking turns is not enough, and believing that cost a flake.** The turn only keeps the observer tests
    /// off each other; the rest of the suite goes on placing and releasing resources on other threads the whole
    /// time an observer is installed, because that is what the ledger is for. So an observer must also ignore
    /// every notification that is not about its own address. The version of this that counted notifications
    /// instead of matching addresses passed for days and failed on a loaded machine — see `WATCH` below.
    static TURN: Mutex<()> = Mutex::new(());

    fn observer_turn() -> std::sync::MutexGuard<'static, ()> {
        TURN.lock().unwrap_or_else(|p| p.into_inner())
    }
    fn placement(address: u64) -> Placement {
        Placement { address, footprint: 4096, dimension: 1, format: 0, width: 4096, height: 0, mips: 0, layout: 0 }
    }

    #[test]
    fn a_placement_is_askable_and_a_release_withdraws_it() {
        let at = next_address();
        assert_eq!(super::at(at), None, "nothing is there before the title puts it there");
        assert_eq!(record(placement(at)), None, "and no address was already in use");
        let found = super::at(at).expect("recorded");
        assert_eq!(found.address, at);
        assert_eq!(found.footprint, 4096);
        assert!(live().contains(&found), "and it is in the enumeration");
        assert_eq!(withdraw(at), Some(found));
        assert_eq!(super::at(at), None, "a release withdraws it, so a stale placement cannot be imported");
        assert_eq!(withdraw(at), None, "and withdrawing twice says so rather than pretending");
    }

    #[test]
    fn an_observer_sees_both_ends_of_a_placements_life() {
        let _turn = observer_turn();
        static SEEN: Mutex<Vec<(Change, u64)>> = Mutex::new(Vec::new());
        fn note(change: Change, p: Placement) {
            SEEN.lock().unwrap_or_else(|p| p.into_inner()).push((change, p.address));
        }
        observe(Some(note));
        let at = next_address();
        record(placement(at));
        withdraw(at);
        observe(None);
        let seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
        // Only this test's own address, because the observer is global and a resource test on another thread is
        // placing and releasing its own resources while this runs. "The last two entries" was the first
        // assertion and failed under exactly that interleaving — the ledger was right; the test was reading
        // other people's notifications.
        let mine: Vec<(Change, u64)> = seen.iter().copied().filter(|(_, a)| *a == at).collect();
        assert_eq!(
            mine,
            vec![(Change::Placed, at), (Change::Released, at)],
            "the observer must see this placement arrive and go, in that order and once each"
        );
    }

    #[test]
    fn an_observer_may_ask_the_ledger_about_what_it_was_told() {
        let _turn = observer_turn();
        // The point of notifying outside the lock: a host that reacts to a placement looks it up. Under a
        // design that notified while holding the lock, this deadlocked the thread — and it was inside the
        // title's own create call, so the title would have hung with it.
        static WATCH: AtomicU64 = AtomicU64::new(0);
        static FOUND: AtomicU64 = AtomicU64::new(0);
        fn look(change: Change, p: Placement) {
            // This test's address and nothing else. The observer is global, so a resource test on another thread
            // placing its own resource calls this callback too; counting those made the expected count grow on a
            // busy machine, which was a wrong test rather than a wrong ledger.
            if change == Change::Placed
                && p.address == WATCH.load(Ordering::Relaxed)
                && super::at(p.address).is_some()
            {
                FOUND.fetch_add(1, Ordering::Relaxed);
            }
        }
        observe(Some(look));
        let at = next_address();
        WATCH.store(at, Ordering::Relaxed);
        record(placement(at));
        withdraw(at);
        observe(None);
        WATCH.store(0, Ordering::Relaxed);
        assert_eq!(FOUND.load(Ordering::Relaxed), 1, "the entry was there for the observer to find");
    }

    #[test]
    fn a_reused_address_is_counted_rather_than_quietly_replaced() {
        let at = next_address();
        let first = Placement { footprint: 1024, ..placement(at) };
        let second = Placement { footprint: 2048, ..placement(at) };
        let before = collisions();
        assert_eq!(record(first), None);
        assert_eq!(record(second), Some(first), "the old entry comes back so the caller can say what it replaced");
        assert_eq!(super::at(at), Some(second), "and the newest placement is the live one");
        assert_eq!(collisions(), before + 1, "the reuse is counted");
        withdraw(at);
    }

    #[test]
    fn an_unsized_placement_records_zero_and_says_so_by_number() {
        // Zero is not "empty", it is "we could not size this". Recorded as zero rather than as a guess, and the
        // reader has to treat it as not-importable; this test exists so the value is never silently defaulted.
        let at = next_address();
        record(Placement { footprint: 0, dimension: 3, format: 0, width: 256, height: 256, ..placement(at) });
        let found = at0(at);
        assert_eq!(found.footprint, 0);
        assert_eq!(found.format, 0, "and the shape that could not be sized is carried along, so the log can name it");
        withdraw(at);
    }

    fn at0(address: u64) -> Placement {
        super::at(address).expect("recorded above")
    }

    #[test]
    fn many_threads_see_their_own_placements_and_no_other_peoples() {
        let base = next_address();
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let address = base + i as u64 * 0x10_0000;
                std::thread::spawn(move || {
                    record(Placement { footprint: 512 + i as usize, ..placement(address) });
                    let mine = at(address);
                    withdraw(address);
                    (mine.map(|p| p.footprint), at(address))
                })
            })
            .collect();
        for thread in threads {
            let (mine, after) = thread.join().expect("no thread panicked");
            assert!(mine.is_some(), "a placement recorded by this thread is visible to it");
            assert!(after.is_none(), "and gone once withdrawn");
        }
    }
}
