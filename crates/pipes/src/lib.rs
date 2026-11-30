//! Pipeline lookups that cannot block the thread that is submitting.
//!
//! The reference layer's `preparing` is 62 ms a frame, and the ordinary log accounts for 17 ms of it;
//! the remaining ~45 ms is not attributed at all (`docs/knowledge.md`). Reading its source says where
//! a large part of that can live: a draw waits for its pipeline. `victory-gpu/src/pipeline/make.rs`
//! allows **`VICTORY_PIPELINE_WAIT_MS` of waiting per title frame** - 500 ms by default, **50 ms in
//! the launcher we measured against** - and the wait is skipped only when thread priorities were
//! refused, which they were not here: the owner is in `@gamemode`, so the waits are live. The span is
//! even named, `"wait for demanded pipeline"`, and it appears in none of the frame line's categories.
//! Whether it consumed its cap in the run we measured cannot be recovered from disk, because no
//! surviving log carries the timeline. What is certain is that the design allows half a 30 fps frame
//! to be spent waiting for shaders on the submitting thread.
//!
//! So this crate makes that unrepresentable. The distinction is carried by the signatures, not by
//! discipline:
//!
//! - [`Store::submit_lookup`] takes `&self`. A call that cannot mutate the store cannot park the
//!   thread on a channel, a condvar or a requeue, because each of those is a mutation. It answers
//!   `Ready`, `Building` or `Absent` and returns.
//! - [`Store::demand`] is where the submitting thread says what it needs, and it is a separate call
//!   whose cost is pushing onto a queue.
//! - [`Store::claim`] and [`Store::finish`] belong to the workers, which build and hand back.
//!
//! What the submitting thread does with `Building` is a policy the caller chooses where it can see the
//! frame: draw without it, draw the previous pipeline, or drop the draw. What it cannot do is wait,
//! because nothing in this file gives it a way to.

use std::collections::HashMap;

/// A pipeline, as the layer identifies one: a hash of the state that picks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key(pub u64);

/// What a lookup answered. There is no variant meaning "it is ready now, after a wait", and that is
/// the whole point of the type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Served {
    /// Built, with the handle the caller submits with.
    Ready(u32),
    /// A worker has it in hand. The frame decides what to draw instead.
    Building,
    /// Nobody has been asked for it yet.
    Absent,
}

/// What one demand did, so the caller can tell a new request from a repeat without a second lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Demanded {
    /// The queue gained it.
    Queued,
    /// Already queued or building; nothing was added.
    Already,
    /// Already built; nothing was needed.
    Have,
}

#[derive(Debug, Clone, Copy)]
enum State {
    Queued,
    Building,
    Ready(u32),
    /// Building failed. Draws asking for it are dropped and it is not re-queued, because a pipeline
    /// that fails every time turns a per-frame miss into a per-frame rebuild of something that can
    /// never succeed.
    Failed,
}

/// The store. One per device, shared: submitting threads only read it and push demands.
#[derive(Debug, Default)]
pub struct Store {
    entries: HashMap<Key, State>,
    /// Keys waiting for a worker, in demand order, with no duplicates.
    queue: Vec<Key>,
    /// Where `queue` holds each queued key, so a repeat demand is O(1) rather than a scan.
    at: HashMap<Key, usize>,
    tally: Tally,
}

/// What the store has done, so the frame line can carry it.
#[derive(Debug, Default, Clone, Copy)]
pub struct Tally {
    pub lookups: u64,
    pub ready: u64,
    pub building: u64,
    pub absent: u64,
    pub queued: u64,
    pub built: u64,
    pub failed: u64,
}

impl Tally {
    /// Misses as a share of lookups: the number that says whether the cache is warm enough to talk
    /// about frame times at all.
    pub fn miss_rate(&self) -> f64 {
        if self.lookups == 0 {
            0.0
        } else {
            (self.building + self.absent) as f64 / self.lookups as f64
        }
    }

    pub fn line(&self) -> String {
        format!(
            "{} lookups, {:.1}% missed ({} building, {} absent), {} queued, {} built, {} failed",
            self.lookups,
            self.miss_rate() * 100.0,
            self.building,
            self.absent,
            self.queued,
            self.built,
            self.failed
        )
    }
}

impl Store {
    pub fn new() -> Self {
        Self::default()
    }

    /// The submitting thread's question. `&self` is the guarantee: no wait is available to a caller
    /// that cannot change anything, and the answer is whatever is true right now.
    pub fn submit_lookup(&self, key: Key) -> Served {
        match self.entries.get(&key) {
            Some(State::Ready(handle)) => Served::Ready(*handle),
            Some(State::Queued) | Some(State::Building) => Served::Building,
            Some(State::Failed) | None => Served::Absent,
        }
    }

    /// The submitting thread says what this frame needs. Cost is a push, and a repeat costs a hash
    /// lookup: a pipeline missed by ten draws in a frame is asked for once.
    pub fn demand(&mut self, key: Key) -> Demanded {
        if let Some(state) = self.entries.get(&key) {
            return match state {
                State::Ready(_) => Demanded::Have,
                State::Queued | State::Building | State::Failed => Demanded::Already,
            };
        }
        self.entries.insert(key, State::Queued);
        self.at.insert(key, self.queue.len());
        self.queue.push(key);
        self.tally.queued += 1;
        Demanded::Queued
    }

    /// A worker takes the oldest thing to build. Returns the key, which the worker compiles.
    pub fn claim(&mut self) -> Option<Key> {
        let key = self.queue.pop_front_key()?;
        self.at.remove(&key);
        if let Some(state) = self.entries.get_mut(&key) {
            *state = State::Building;
        }
        Some(key)
    }

    /// A worker finished. The next frame's lookup gets it; this frame already answered itself.
    pub fn finish(&mut self, key: Key, handle: u32) {
        self.entries.insert(key, State::Ready(handle));
        self.tally.built += 1;
    }

    /// A worker could not build it. The key stays known so it is never asked for again.
    pub fn fail(&mut self, key: Key) {
        self.entries.insert(key, State::Failed);
        self.tally.failed += 1;
    }

    /// Keys still wanted, for a log line about what is not ready yet.
    pub fn pending(&self) -> usize {
        self.queue.len()
    }

    pub fn known(&self) -> usize {
        self.entries.len()
    }

    /// Counts what the submitting side saw. Called once per lookup by the host layer, so the frame
    /// line can say whether the frame was bound by pipelines or by something else.
    pub fn note(&mut self, served: Served) {
        self.tally.lookups += 1;
        match served {
            Served::Ready(_) => self.tally.ready += 1,
            Served::Building => self.tally.building += 1,
            Served::Absent => self.tally.absent += 1,
        }
    }

    pub fn tally(&self) -> Tally {
        self.tally
    }
}

/// A Vec used as a FIFO with the front removed in batches, which is what a frame's worth of claims
/// looks like. Kept small and explicit rather than pulling in a ring-buffer crate for eight lines.
trait PopFrontKey {
    fn pop_front_key(&mut self) -> Option<Key>;
}

impl PopFrontKey for Vec<Key> {
    fn pop_front_key(&mut self) -> Option<Key> {
        if self.is_empty() {
            return None;
        }
        let key = self.remove(0);
        Some(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u64) -> Key {
        Key(n)
    }

    /// An unknown pipeline answers Absent and returns. The reference's equivalent waits up to the
    /// frame's budget, which is the cost this type exists to make impossible.
    #[test]
    fn a_miss_answers_instead_of_waiting() {
        let store = Store::new();
        assert_eq!(store.submit_lookup(key(1)), Served::Absent);
    }

    /// A pipeline under construction is reported as such, not waited for.
    #[test]
    fn a_build_in_flight_is_reported_not_waited_on() {
        let mut store = Store::new();
        store.demand(key(7));
        assert_eq!(store.submit_lookup(key(7)), Served::Building);
        store.claim();
        assert_eq!(store.submit_lookup(key(7)), Served::Building, "claimed and still building");
    }

    /// Ten draws using one new pipeline ask for it once.
    #[test]
    fn a_repeat_demand_costs_nothing_extra() {
        let mut store = Store::new();
        assert_eq!(store.demand(key(3)), Demanded::Queued);
        for _ in 0..9 {
            assert_eq!(store.demand(key(3)), Demanded::Already);
        }
        assert_eq!(store.pending(), 1);
    }

    /// Once built, the next lookup gets the handle - and the frame that asked does not get it
    /// retroactively, which is the honest shape of an asynchronous build.
    #[test]
    fn a_finished_pipeline_is_served_next_frame() {
        let mut store = Store::new();
        store.demand(key(9));
        let claimed = store.claim().expect("something to build");
        store.finish(claimed, 4242);
        assert_eq!(store.submit_lookup(key(9)), Served::Ready(4242));
        assert_eq!(store.demand(key(9)), Demanded::Have);
    }

    /// A pipeline that cannot be built is asked for once. Without this, every frame re-queues a
    /// compile that can never succeed.
    #[test]
    fn a_failed_pipeline_is_not_rebuilt_every_frame() {
        let mut store = Store::new();
        store.demand(key(5));
        let k = store.claim().unwrap();
        store.fail(k);
        assert_eq!(store.submit_lookup(key(5)), Served::Absent);
        assert_eq!(store.demand(key(5)), Demanded::Already);
        assert_eq!(store.pending(), 0, "a known failure is not queued again");
    }

    /// Demands keep their order, so what the frame needed first is built first.
    #[test]
    fn the_queue_is_in_demand_order() {
        let mut store = Store::new();
        for n in [11, 12, 13] {
            store.demand(key(n));
        }
        assert_eq!(store.claim(), Some(key(11)));
        assert_eq!(store.claim(), Some(key(12)));
        assert_eq!(store.claim(), Some(key(13)));
        assert_eq!(store.claim(), None);
    }

    /// The tally is what the frame line will say, so its miss rate must mean what it says.
    #[test]
    fn the_miss_rate_counts_misses_not_lookups() {
        let mut store = Store::new();
        store.demand(key(1));
        store.claim();
        store.finish(key(1), 1);
        for _ in 0..3 {
            let served = store.submit_lookup(key(1));
            store.note(served);
        }
        let served = store.submit_lookup(key(2));
        store.note(served);
        let tally = store.tally();
        assert_eq!(tally.lookups, 4);
        assert_eq!((tally.miss_rate() * 100.0).round(), 25.0, "three ready, one absent");
    }
}
