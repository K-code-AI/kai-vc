//! A thread that only drops what it is handed: the retired objects
//! `host::bury` lets go, once the submissions that may use them have run
//! on the card (`VICTORY_BURY_ASIDE=0`: dropped by the thread that buries,
//! as before).
//!
//! On the relay's thread that release came after the finished count and
//! before the line's ranges and the waiters woken, in what the landing line
//! calls "the rest" (about 7 ms a frame in the first gameplay area,
//! 2026-11-28; the landing line's "burying" says how much of that it is).
//! What costs is the frees, not the references: on an RTX 5070 Ti
//! (`acceptance_burying_aside`, medians of 10 alternating runs) 20,000 references
//! to live textures took 0.14 ms to let go, 100 buffers and 20 textures
//! freed 12.7 ms, both 13.9 ms on the thread that lands and 0.01 ms handed
//! here.
//!
//! What is handed is past its last use on the card: `bury` takes only what
//! waited for submissions [`super::bury_lag`] older than one that has
//! finished. Dropping it later, on another thread, changes nothing for the
//! card. D3D12 objects are free-threaded, and what else the retired objects
//! do when dropped is counters and giving slots back to a pool under its
//! own lock, as on any thread that finishes a submission.
//!
//! Memory stays bounded: past [`MOST`] objects handed and not yet dropped,
//! a batch is dropped by the thread that buries, at the old cost (counted
//! for the relay's line), until the thread has caught up.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Condvar, Mutex};
use std::thread::JoinHandle;

/// Objects handed and not yet dropped past which the burying thread drops a
/// batch itself: some six frames of the first gameplay area's 20,000.
pub(crate) const MOST: usize = 1 << 17;

/// The counts the 5-second line shows.
#[derive(Default)]
pub(crate) struct Counts {
    /// Objects handed and not yet dropped, and the most there were since the
    /// line last looked.
    pending: Mutex<(usize, usize)>,
    drained: Condvar,
    /// Objects dropped by the thread, its microseconds dropping them, the
    /// batches.
    pub(crate) dropped: AtomicU64,
    pub(crate) dropping_us: AtomicU64,
    pub(crate) batches: AtomicU64,
    /// Objects the burying thread dropped itself, the thread being behind.
    pub(crate) behind: AtomicU64,
}

impl Counts {
    /// Objects handed and not yet dropped now; the most since the last call.
    pub(crate) fn backlog(&self) -> (usize, usize) {
        let mut p = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let peak = p.1;
        p.1 = p.0;
        (p.0, peak)
    }
}

/// The dropping thread and the way to it. Dropped (in tests), it drops all
/// it was handed and its thread ends.
pub(crate) struct Grave<T: Send + 'static> {
    send: Option<mpsc::Sender<Vec<T>>>,
    thread: Option<JoinHandle<()>>,
    counts: std::sync::Arc<Counts>,
    most: usize,
}

impl<T: Send + 'static> Grave<T> {
    /// The thread, below normal priority: what it drops waits for nothing.
    /// None when no thread can be made.
    pub(crate) fn new(name: &str, most: usize) -> Option<Self> {
        let (send, receive) = mpsc::channel::<Vec<T>>();
        let counts = std::sync::Arc::new(Counts::default());
        let theirs = counts.clone();
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                #[cfg(windows)]
                {
                    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
                    // SAFETY: this thread's own priority.
                    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
                }
                // Until every sender is gone and all that was sent is dropped.
                while let Ok(batch) = receive.recv() {
                    let n = batch.len();
                    let began = std::time::Instant::now();
                    drop(batch);
                    theirs.dropping_us.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                    theirs.dropped.fetch_add(n as u64, Ordering::Relaxed);
                    theirs.batches.fetch_add(1, Ordering::Relaxed);
                    let mut p = theirs.pending.lock().unwrap_or_else(|e| e.into_inner());
                    p.0 -= n;
                    if p.0 == 0 {
                        theirs.drained.notify_all();
                    }
                }
            })
            .ok()?;
        Some(Grave {
            send: Some(send),
            thread: Some(thread),
            counts,
            most,
        })
    }

    pub(crate) fn counts(&self) -> &Counts {
        &self.counts
    }

    /// Gives `batch` to the thread to drop; whether it took it. Not when it
    /// is [`MOST`] behind (unless it holds nothing: a batch bigger than that
    /// still goes) or gone: the batch is then dropped here, now.
    pub(crate) fn hand(&self, batch: Vec<T>) -> bool {
        let n = batch.len();
        if n == 0 {
            return true;
        }
        {
            let mut p = self.counts.pending.lock().unwrap_or_else(|e| e.into_inner());
            if p.0 > 0 && p.0 + n > self.most {
                drop(p);
                self.counts.behind.fetch_add(n as u64, Ordering::Relaxed);
                drop(batch);
                return false;
            }
            p.0 += n;
            p.1 = p.1.max(p.0);
        }
        let Some(send) = &self.send else {
            unreachable!("the sender goes only when the grave does")
        };
        if let Err(mpsc::SendError(batch)) = send.send(batch) {
            // The thread is gone (it panicked): dropped here, as before.
            let mut p = self.counts.pending.lock().unwrap_or_else(|e| e.into_inner());
            p.0 -= n;
            drop(p);
            self.counts.behind.fetch_add(n as u64, Ordering::Relaxed);
            drop(batch);
            return false;
        }
        true
    }

    /// Waits until all that was handed has been dropped, at most `limit`;
    /// whether it was.
    #[cfg(test)]
    pub(crate) fn drained(&self, limit: std::time::Duration) -> bool {
        let p = self.counts.pending.lock().unwrap_or_else(|e| e.into_inner());
        let (p, _) = self
            .counts
            .drained
            .wait_timeout_while(p, limit, |p| p.0 > 0)
            .unwrap_or_else(|e| e.into_inner());
        p.0 == 0
    }
}

impl<T: Send + 'static> Drop for Grave<T> {
    fn drop(&mut self) {
        // The thread drops what is still on its way, then ends.
        self.send = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    /// Counts its drops, and on which thread the last one was.
    struct Body(Arc<(AtomicUsize, Mutex<Option<std::thread::ThreadId>>)>);
    impl Drop for Body {
        fn drop(&mut self) {
            self.0.0.fetch_add(1, Ordering::SeqCst);
            *self.0.1.lock().unwrap() = Some(std::thread::current().id());
        }
    }

    fn bodies(n: usize, seen: &Arc<(AtomicUsize, Mutex<Option<std::thread::ThreadId>>)>) -> Vec<Body> {
        (0..n).map(|_| Body(seen.clone())).collect()
    }

    #[test]
    fn what_is_handed_is_dropped_on_the_thread() {
        let grave = Grave::new("test-grave", MOST).unwrap();
        let seen = Arc::new((AtomicUsize::new(0), Mutex::new(None)));
        assert!(grave.hand(bodies(1000, &seen)));
        assert!(grave.hand(bodies(24, &seen)));
        assert!(grave.drained(Duration::from_secs(10)));
        assert_eq!(seen.0.load(Ordering::SeqCst), 1024);
        let on = seen.1.lock().unwrap().unwrap();
        assert_ne!(on, std::thread::current().id(), "dropped on the grave's thread");
        assert_eq!(grave.counts().dropped.load(Ordering::Relaxed), 1024);
        assert_eq!(grave.counts().behind.load(Ordering::Relaxed), 0);
        assert_eq!(grave.counts().backlog(), (0, 1024));
    }

    #[test]
    fn nothing_is_dropped_before_its_submission_and_the_lag() {
        let seen = Arc::new((AtomicUsize::new(0), Mutex::new(None)));
        let grave = Grave::new("test-grave", MOST).unwrap();
        // Retired while submissions 1-100 ran, in order, as `retire` keeps them.
        let mut retired: std::collections::VecDeque<(u64, Body)> = (1..=100).map(|at| (at, Body(seen.clone()))).collect();
        let lag = 64;
        // As `bury` asks: with submission 50 finished nothing is due yet.
        assert!(super::super::due(&mut retired, 50u64.saturating_sub(lag)).is_empty());
        assert_eq!(retired.len(), 100);
        // With 100 finished, those that waited for 1-36.
        let due = super::super::due(&mut retired, 100 - lag);
        assert_eq!(due.len(), 36);
        assert!(grave.hand(due));
        assert!(grave.drained(Duration::from_secs(10)));
        assert_eq!(seen.0.load(Ordering::SeqCst), 36);
        assert_eq!(retired.front().map(|(at, _)| *at), Some(37), "the rest still wait");
        // A number out of order (threads that overtook each other) holds
        // those behind it until it is due itself.
        let mut retired: std::collections::VecDeque<(u64, Body)> =
            [5, 9, 7, 8].into_iter().map(|at| (at, Body(seen.clone()))).collect();
        assert_eq!(super::super::due(&mut retired, 8).len(), 1);
        assert_eq!(retired.len(), 3);
    }

    #[test]
    fn dropping_the_grave_drops_all_it_holds_and_ends_its_thread() {
        let seen = Arc::new((AtomicUsize::new(0), Mutex::new(None)));
        let gate = Arc::new(Mutex::new(()));
        /// Holds the thread until the test lets it go.
        struct Gate(Arc<Mutex<()>>);
        impl Drop for Gate {
            fn drop(&mut self) {
                drop(self.0.lock().unwrap());
            }
        }
        let grave: Grave<Box<dyn std::any::Any + Send>> = Grave::new("test-grave", MOST).unwrap();
        let held = gate.lock().unwrap();
        assert!(grave.hand(vec![Box::new(Gate(gate.clone()))]));
        for _ in 0..10 {
            assert!(grave.hand(bodies(100, &seen).into_iter().map(|b| Box::new(b) as Box<dyn std::any::Any + Send>).collect()));
        }
        // Nothing after the gate is dropped yet.
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(seen.0.load(Ordering::SeqCst), 0);
        drop(held);
        let began = std::time::Instant::now();
        drop(grave);
        assert_eq!(seen.0.load(Ordering::SeqCst), 1000, "all dropped before the grave is gone");
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_grave_behind_hands_back_and_stays_bounded() {
        let seen = Arc::new((AtomicUsize::new(0), Mutex::new(None)));
        let gate = Arc::new(Mutex::new(()));
        struct Gate(Arc<Mutex<()>>);
        impl Drop for Gate {
            fn drop(&mut self) {
                drop(self.0.lock().unwrap());
            }
        }
        let grave: Grave<Box<dyn std::any::Any + Send>> = Grave::new("test-grave", 100).unwrap();
        let boxed = |n| bodies(n, &seen).into_iter().map(|b| Box::new(b) as Box<dyn std::any::Any + Send>).collect::<Vec<_>>();
        let held = gate.lock().unwrap();
        // The thread stands at the gate with one object handed.
        assert!(grave.hand(vec![Box::new(Gate(gate.clone()))]));
        assert!(grave.hand(boxed(99)));
        // 100 handed: one more is past the bound, dropped here, now.
        assert!(!grave.hand(boxed(5)));
        assert_eq!(seen.0.load(Ordering::SeqCst), 5);
        assert_eq!(*seen.1.lock().unwrap(), Some(std::thread::current().id()));
        assert_eq!(grave.counts().behind.load(Ordering::Relaxed), 5);
        assert_eq!(grave.counts().backlog().0, 100);
        drop(held);
        assert!(grave.drained(Duration::from_secs(10)));
        assert_eq!(seen.0.load(Ordering::SeqCst), 104);
        // Caught up: handed again, even a batch bigger than the bound.
        assert!(grave.hand(boxed(500)));
        assert!(grave.drained(Duration::from_secs(10)));
        assert_eq!(seen.0.load(Ordering::SeqCst), 604);
    }

    /// `bury`'s own path: with the grave what is due is dropped on its
    /// thread and the burying thread returns before it is; without, here,
    /// before `bury_from` returns. What is not due stays either way.
    #[test]
    fn bury_drops_on_the_grave_with_the_switch_and_here_without() {
        let here = std::thread::current().id();
        for aside in [true, false] {
            let seen = Arc::new((AtomicUsize::new(0), Mutex::new(None)));
            let grave = Grave::new("test-grave", MOST).unwrap();
            let retired: Mutex<std::collections::VecDeque<(u64, Body)>> =
                Mutex::new((1..=10).map(|at| (at, Body(seen.clone()))).collect());
            // Submission 9 finished, lag 4: those of 1-5 are due.
            super::super::bury_from(&retired, 9, 4, aside.then_some(&grave));
            if !aside {
                assert_eq!(seen.0.load(Ordering::SeqCst), 5, "dropped before bury returns");
            }
            assert!(grave.drained(Duration::from_secs(10)));
            assert_eq!(seen.0.load(Ordering::SeqCst), 5);
            let on = seen.1.lock().unwrap().unwrap();
            assert_eq!(on == here, !aside, "aside {aside}: dropped on the grave's thread only with the switch");
            assert_eq!(grave.counts().dropped.load(Ordering::Relaxed), if aside { 5 } else { 0 });
            assert_eq!(retired.lock().unwrap().front().map(|(at, _)| *at), Some(6));
            // Nothing more is due at the same count.
            super::super::bury_from(&retired, 9, 4, aside.then_some(&grave));
            assert!(grave.drained(Duration::from_secs(10)));
            assert_eq!(seen.0.load(Ordering::SeqCst), 5);
        }
    }

    /// A landing tells the line and wakes its waiters before it buries with
    /// the grave, and after it without (as before the grave); with no flight
    /// landed it buries nothing.
    #[test]
    fn a_landing_tells_before_it_buries_only_with_the_grave() {
        let order = |last: u64, aside: bool| {
            let done = std::cell::RefCell::new(Vec::new());
            super::super::tell_and_bury(last, aside, |n| done.borrow_mut().push(format!("bury {n}")), || done.borrow_mut().push("tell".into()));
            done.into_inner()
        };
        assert_eq!(order(7, true), ["tell", "bury 7"]);
        assert_eq!(order(7, false), ["bury 7", "tell"]);
        assert_eq!(order(0, true), ["tell"]);
        assert_eq!(order(0, false), ["tell"]);
    }

    /// End to end on the software adapter: a resource that a submission
    /// still waiting on the queue copies from, retired with that
    /// submission's number, is not let go while the submission waits, nor
    /// after it ran until `lag` more have finished; then it is dropped on
    /// the grave's thread and the runtime's object loses that reference.
    /// The object it is held in reads the fence as it is dropped.
    #[cfg(windows)]
    #[test]
    fn a_resource_a_running_submission_uses_goes_only_after_its_fence_and_the_lag() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::Win32::Graphics::Dxgi::*;
        use windows::core::{IUnknown, Interface};

        // SAFETY: plain DXGI queries and device creation on the software adapter.
        let device: ID3D12Device = unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("a DXGI factory");
            let adapter: IDXGIAdapter = factory.EnumWarpAdapter().expect("the software adapter");
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).expect("a device");
            device.unwrap()
        };
        let buffer = || -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 64 << 10,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain object creation.
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) }
                .expect("a buffer");
            made.unwrap()
        };
        // SAFETY: plain object creation.
        let (queue, allocator, fence, gate) = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let gate: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            (queue, allocator, fence, gate)
        };
        let (source, target) = (buffer(), buffer());
        // Submission 1 copies from `source`, behind a wait on `gate` the
        // test opens: until then it is on the queue, not run.
        // SAFETY: a list recorded, closed and sent; the queue waits for
        // `gate` first, and signals `fence` with 1 once the copy is done.
        unsafe {
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            list.CopyBufferRegion(&target, 0, &source, 0, 64 << 10);
            list.Close().unwrap();
            queue.Wait(&gate, 1).unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
        }
        // The runtime's count of references to the source (one ours here).
        let witness: IUnknown = source.cast().unwrap();
        let refs = || {
            // SAFETY: a reference taken and given back on a live object; the
            // second call's result is the count with ours.
            unsafe {
                (witness.vtable().AddRef)(witness.as_raw());
                (witness.vtable().Release)(witness.as_raw())
            }
        };
        /// Holds the source as `retire` would, and notes on which thread
        /// and at which fence value it is let go.
        struct Probe {
            _source: ID3D12Resource,
            fence: ID3D12Fence,
            seen: Arc<Mutex<Option<(std::thread::ThreadId, u64)>>>,
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                // SAFETY: a plain query.
                let at = unsafe { self.fence.GetCompletedValue() };
                *self.seen.lock().unwrap() = Some((std::thread::current().id(), at));
            }
        }
        struct Sent(#[allow(dead_code)] Probe);
        // SAFETY: what it holds is D3D12 objects (free-threaded).
        unsafe impl Send for Sent {}
        let seen = Arc::new(Mutex::new(None));
        let retired: Mutex<std::collections::VecDeque<(u64, Sent)>> = Mutex::new(
            [(
                1,
                Sent(Probe {
                    _source: source,
                    fence: fence.clone(),
                    seen: seen.clone(),
                }),
            )]
            .into(),
        );
        let held = refs();
        let grave = Grave::new("test-grave", MOST).unwrap();
        let lag = 4;
        // SAFETY: a plain query.
        let completed = || unsafe { fence.GetCompletedValue() };
        let wait_for = |value: u64| {
            let began = std::time::Instant::now();
            while completed() < value {
                assert!(began.elapsed() < Duration::from_secs(30), "the queue did not reach {value}");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let bury = || {
            super::super::bury_from(&retired, completed(), lag, Some(&grave));
            assert!(grave.drained(Duration::from_secs(10)));
        };
        // Submission 1 waits on the queue: nothing goes.
        for _ in 0..3 {
            bury();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(completed(), 0);
        assert!(seen.lock().unwrap().is_none(), "let go while its submission waits");
        assert_eq!(refs(), held);
        // It runs; then each later one, and only `lag` after it the source goes.
        // SAFETY: the CPU side of the gate, once.
        unsafe { gate.Signal(1) }.unwrap();
        wait_for(1);
        for value in 1..=1 + lag {
            if value > 1 {
                // SAFETY: a signal on the queue.
                unsafe { queue.Signal(&fence, value) }.unwrap();
                wait_for(value);
            }
            bury();
            let gone = seen.lock().unwrap().is_some();
            assert_eq!(gone, value > lag, "at {value} finished, lag {lag}");
            assert_eq!(refs(), if gone { held - 1 } else { held });
        }
        let (on, at) = seen.lock().unwrap().unwrap();
        assert_ne!(on, std::thread::current().id(), "dropped on the grave's thread");
        assert!(at > lag, "let go at fence value {at}");
        assert!(retired.lock().unwrap().is_empty());
        drop(target);
    }

    /// Acceptance: what burying a frame's retired objects costs the thread
    /// that lands, and how long a waiter for the landing waits, released
    /// there before the waiter is woken (`VICTORY_BURY_ASIDE=0`) or handed
    /// to the grave after; on the default adapter, alternating runs of each,
    /// medians printed. With `VICTORY_ACCEPTANCE=1`, in a release build and
    /// a run of its own (`cargo test --release -p victory-gpu --lib
    /// acceptance_burying -- --test-threads=1 --nocapture`), fails unless
    /// both are at least ten times as short with the grave. Measured on an
    /// RTX 5070 Ti (10 runs of 30 frames): 13.9 ms against 0.01 ms.
    /// `BURY_REFS` (20,000: the slots' old resources, references to live
    /// textures), `BURY_BUFFERS` (100 buffers of 64 KiB-2 MiB) and
    /// `BURY_TEXTURES` (20 of 1024x1024) freed each frame, `BURY_RUNS` (1 of
    /// each), `BURY_FRAMES` (5 a run).
    #[cfg(windows)]
    #[test]
    fn acceptance_burying_aside() {
        use super::super::Retired;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;

        let env = |k: &str, d: usize| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        let (refs, buffers, textures) = (env("BURY_REFS", 20_000), env("BURY_BUFFERS", 100), env("BURY_TEXTURES", 20));
        let (runs, frames) = (env("BURY_RUNS", 1), env("BURY_FRAMES", 5));
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: device creation on the default adapter.
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_err() {
            return;
        }
        let Some(device) = device else { return };
        let committed = |desc: &D3D12_RESOURCE_DESC| -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain object creation.
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) }
                .expect("a resource");
            made.unwrap()
        };
        let texture = |side: u64| {
            committed(&D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: side,
                Height: side as u32,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            })
        };
        let buffer = |bytes: u64| {
            committed(&D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            })
        };
        // The textures the slots' old resources name, alive throughout.
        let live: Vec<ID3D12Resource> = (0..1000).map(|_| texture(128)).collect();
        let frame = |n: usize| -> Vec<Retired> {
            let mut batch: Vec<Retired> = (0..refs).map(|i| Retired::Resource(live[(i * 7 + n) % live.len()].clone())).collect();
            batch.extend((0..buffers).map(|i| Retired::Any(Box::new(buffer((64 << 10) << (i % 6))))));
            batch.extend((0..textures).map(|_| Retired::Any(Box::new(texture(1024)))));
            batch
        };
        // A waiter for the landing, as the submitting thread's relay waits
        // and the title's presents are: the landing's number, when it woke.
        let landed = Arc::new((Mutex::new((0u64, None::<std::time::Instant>)), Condvar::new()));
        let theirs = landed.clone();
        let waiter = std::thread::spawn(move || {
            let mut want = 1;
            loop {
                let l = theirs.0.lock().unwrap();
                let mut l = theirs.1.wait_while(l, |l| l.0 < want).unwrap();
                if l.0 == u64::MAX {
                    return;
                }
                l.1 = Some(std::time::Instant::now());
                want = l.0 + 1;
            }
        });
        let grave = Grave::new("test-grave", MOST).unwrap();
        let mut count = 0u64;
        let median = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        // Per run: the medians of the lander's burying and the waiter's wait.
        let mut results: [Vec<(f64, f64)>; 2] = [Vec::new(), Vec::new()];
        let mut grave_ms = Vec::new();
        for run in 0..runs * 2 {
            let aside = run % 2 == 1;
            let (mut lander, mut waited) = (Vec::new(), Vec::new());
            let dropping_before = grave.counts().dropping_us.load(Ordering::Relaxed);
            for n in 0..frames {
                let batch = frame(n);
                // The grave done with the last frame's, the waiter waiting.
                assert!(grave.drained(Duration::from_secs(30)));
                std::thread::sleep(Duration::from_millis(2));
                count += 1;
                let began = std::time::Instant::now();
                let publish = || {
                    let mut l = landed.0.lock().unwrap();
                    l.0 = count;
                    l.1 = None;
                    landed.1.notify_all();
                };
                if aside {
                    publish();
                    grave.hand(batch);
                } else {
                    drop(batch);
                    publish();
                }
                lander.push(began.elapsed().as_secs_f64() * 1000.0);
                let woke = loop {
                    if let Some(at) = landed.0.lock().unwrap().1 {
                        break at;
                    }
                    std::thread::yield_now();
                };
                waited.push((woke - began).as_secs_f64() * 1000.0);
            }
            assert!(grave.drained(Duration::from_secs(30)));
            if aside {
                let us = grave.counts().dropping_us.load(Ordering::Relaxed) - dropping_before;
                grave_ms.push(us as f64 / 1000.0 / frames as f64);
            }
            let (l, w) = (median(lander), median(waited));
            let how = if aside { "aside" } else { "inline" };
            println!("run {run} {how}: burying on the lander {l:.3} ms, the waiter's wait {w:.3} ms (medians of {frames} frames)");
            results[usize::from(aside)].push((l, w));
        }
        {
            let mut l = landed.0.lock().unwrap();
            l.0 = u64::MAX;
            landed.1.notify_all();
        }
        waiter.join().unwrap();
        for (aside, r) in results.iter().enumerate() {
            println!(
                "VICTORY_BURY_ASIDE={aside} ({} runs; {refs} references, {buffers} buffers, {textures} textures a frame): burying on \
                 the lander {:.3} ms, the waiter's wait {:.3} ms (medians of the runs' medians)",
                r.len(),
                median(r.iter().map(|r| r.0).collect()),
                median(r.iter().map(|r| r.1).collect()),
            );
        }
        println!("the grave's own dropping per frame: {:.3} ms (median of the aside runs)", median(grave_ms));
        let [inline, aside] = results.map(|r| (median(r.iter().map(|r| r.0).collect()), median(r.iter().map(|r| r.1).collect())));
        let checked = std::env::var_os("VICTORY_ACCEPTANCE").is_some_and(|v| v == "1");
        assert!(
            !checked || cfg!(debug_assertions) || (inline.0 >= 10.0 * aside.0 && inline.1 >= 10.0 * aside.1),
            "burying {:.3} ms against {:.3}, the waiter's wait {:.3} ms against {:.3}: asked for ten times as short",
            inline.0,
            aside.0,
            inline.1,
            aside.1
        );
    }
}
