//! `xapu.dll` — the audio decoder: Opus packets in, PCM out, through a command queue per stream.
//!
//! # What this path is
//!
//! The title streams its audio compressed and hands the blocks to this coprocessor to decode. It connects
//! once for a number of streams, then per stream: activate it with a channel count, and submit one process
//! command per packet, each of which names an input packet and an output buffer. Every command gets a
//! result the title dequeues in order, carrying how many frames came out and whether the packet decoded.
//!
//! Unlike the DSP in `crates/chad`, **this one decodes for real.** The format is Opus, there is a
//! BSD-licensed pure-Rust decoder, and it is in the offline registry on this machine — so the alternative
//! was not "harder later", it was shipping a game with every line of dialogue and every music track
//! replaced by silence. Reverb returning dry is a loss; a silent game is a different product.
//!
//! ```text
//! 0x00  kind             which of the five commands
//! 0x04  stream           which stream, under the connection's limit
//! 0x08  sequence         the title's own counter, echoed in the result
//! 0x0c  options          bit 0 asks for the result event to be set
//! 0x10  context          the title's pointer, echoed untouched
//! ```
//!
//! # What is not done
//!
//! Variable pitch. A process command carries a target pitch and a ramp; we decode at the packet's own rate
//! and report pitch 1.0, so audio played at anything other than normal speed comes back at normal speed.
//! A command that asks for something else is logged once rather than honoured silently, because the
//! difference is audible and the log is where a discrepancy like that belongs.
//!
//! Rate conversion is not implemented either: a connection asking for a processing kind other than Opus
//! decode is refused with `E_NOTIMPL` and the value named, which is the console's own answer for a
//! capability it does not have.
//!
//! # The two ways this hangs or lies
//!
//! **A result is a promise about memory the title owns.** The result echoes the input and output pointers
//! along with the frame count, and the title reads its output buffer as soon as the result arrives. A
//! frame count larger than what was actually written is not a wrong number, it is the title playing
//! whatever was in the buffer before — old audio, or nothing, at a length we asserted. So the count comes
//! from what was written and nothing else.
//!
//! **The per-stream queue count has to survive a title that dequeues what it never queued.** The reference
//! decrements unconditionally; a title doing that wraps the counter to four billion and the queue is never
//! full again, which turns a bounded queue into an unbounded one and the connection's memory into a slow
//! leak. This file saturates at zero and says so.
//!
//! # The rule
//!
//! Nothing here may panic; the caller is Windows. Every path returns an `HRESULT`, a count, or a result
//! with an error in it.

// The names are the API's, spelled as the title's import table spells them.
#![allow(non_snake_case)]

use core::ffi::c_void;
use opus_pure::OpusDecoder;
use std::alloc::Layout;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};

/// A Windows `HRESULT`.
pub type HResult = i32;

/// A Win32 event handle, or null.
type Handle = *mut c_void;

const S_OK: HResult = 0;
const E_POINTER: HResult = 0x8000_4003_u32 as i32;
const E_INVALIDARG: HResult = 0x8007_0057_u32 as i32;
const E_OUTOFMEMORY: HResult = 0x8007_000E_u32 as i32;
const E_NOTIMPL: HResult = 0x8000_4001_u32 as i32;

/// The coprocessor's own codes. These are the values a title branches on, so they are the console's and
/// not ours to choose.
const QUEUE_FULL: HResult = 0x8AC8_1000_u32 as i32;
const PENDING_RESULTS: HResult = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HResult = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HResult = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HResult = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HResult = 0x8AC8_1008_u32 as i32;

/// The one processing kind we have: Opus decode.
const DECODE_OPUS: u32 = 1;

/// The five commands.
const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command options and connection options.
const SIGNAL: u32 = 1;
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

/// The longest Opus packet duration at 48 kHz: 120 ms.
const MAX_FRAMES: usize = 5760;
/// Streams a connection may open, and commands it may have in flight per stream.
const STREAMS_MAX: u32 = 500;
const COMMANDS_PER_STREAM_MAX: u32 = 16;

/// What a connection asks for.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct ConnectInput {
    pub process: u32,
    pub streams: u32,
    pub commands_per_stream: u32,
    /// Bytes of arena the title wants for its packets. We allocate it and hand the address back.
    pub memory: u32,
    pub frames_per_output: u32,
    pub options: u32,
}

const _: () = assert!(std::mem::size_of::<ConnectInput>() == 24);

/// What a connection gets back.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ConnectOutput {
    pub memory: *mut c_void,
    /// Signalled when a result the title asked to be signalled about arrives. Null without the option.
    pub result_event: Handle,
}

/// What every command starts with, and what its result echoes.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct CommandId {
    pub kind: u32,
    pub stream: u32,
    pub sequence: u32,
    pub options: u32,
    pub context: u64,
}

const _: () = assert!(std::mem::size_of::<CommandId>() == 24);

/// Opens a stream: how many channels, and the decoder's initialisation bytes.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct Activate {
    pub id: CommandId,
    pub channels: u32,
    pub init_length: u32,
    pub init: *const c_void,
    pub start_pitch: f32,
    pub processing_length: u32,
    pub processing: *mut c_void,
}

const _: () = assert!(std::mem::size_of::<Activate>() == 56);

/// Decodes one packet.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct Process {
    pub id: CommandId,
    pub pitch_ramp: f32,
    pub target_pitch: f32,
    pub first_frame: u32,
    pub frame_count: u32,
    pub input_length: u32,
    pub input: *const u8,
    pub output_length: u32,
    pub output: *mut u8,
}

const _: () = assert!(std::mem::size_of::<Process>() == 64);
const _: () = assert!(std::mem::offset_of!(Process, first_frame) == 0x20);
const _: () = assert!(std::mem::offset_of!(Process, frame_count) == 0x24);
const _: () = assert!(std::mem::offset_of!(Process, input_length) == 0x28);
const _: () = assert!(std::mem::offset_of!(Process, input) == 0x2c);
const _: () = assert!(std::mem::offset_of!(Process, output_length) == 0x34);
const _: () = assert!(std::mem::offset_of!(Process, output) == 0x38);

/// The result of one command, dequeued in the order the commands came in.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct ApuResult {
    pub id: CommandId,
    pub state: u32,
    pub state_data: u64,
    pub usec: u64,
    pub error: HResult,
    /// Frames written to `output`.
    pub frames: u32,
    /// Bytes written to `output`.
    pub output_length: u32,
    pub output: *mut u8,
    pub pitch: f32,
    pub input_length: u32,
    pub input: *const u8,
}

const _: () = assert!(std::mem::size_of::<ApuResult>() == 80);
// Pinned field by field, because the title reads this buffer by offset and a field that slides four bytes
// returns a frame count where the pitch belongs. The Wine probe writes and reads these same offsets by
// hand, from another process; when the two disagree, one of them is wrong in a way the compiler cannot
// see, and that is exactly the disagreement these lines exist to turn into a build failure.
const _: () = assert!(std::mem::offset_of!(ApuResult, state) == 0x18);
const _: () = assert!(std::mem::offset_of!(ApuResult, state_data) == 0x1c);
const _: () = assert!(std::mem::offset_of!(ApuResult, usec) == 0x24);
const _: () = assert!(std::mem::offset_of!(ApuResult, error) == 0x2c);
const _: () = assert!(std::mem::offset_of!(ApuResult, frames) == 0x30);
const _: () = assert!(std::mem::offset_of!(ApuResult, output_length) == 0x34);
const _: () = assert!(std::mem::offset_of!(ApuResult, output) == 0x38);
const _: () = assert!(std::mem::offset_of!(ApuResult, pitch) == 0x40);
const _: () = assert!(std::mem::offset_of!(ApuResult, input) == 0x48);

// SAFETY: the raw pointers in `ApuResult` are the title's addresses, carried through and never followed
// after the result is built.
unsafe impl Send for ApuResult {}
unsafe impl Sync for ApuResult {}

/// One connection: its arena, its optional event, and the queue state.
pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    event: Handle,
    options: u32,
    per_stream: u32,
    state: Mutex<State>,
    since: std::time::Instant,
}

// SAFETY: everything mutable is behind `state`; `memory` and `event` are never mutated after connect.
unsafe impl Send for Connection {}
unsafe impl Sync for Connection {}

struct State {
    /// One decoder per stream, present once the title has activated it.
    streams: Vec<Option<OpusDecoder>>,
    /// Commands queued and not yet dequeued, per stream.
    queued: Vec<u32>,
    results: VecDeque<ApuResult>,
    commands: u32,
    dequeued: u32,
    /// Scratch for decoding, grown once and reused.
    ///
    /// This is the whole reason `State` owns a buffer: a title submits one command per audio packet per
    /// stream, and allocating and zeroing 46 KB for each — at 500 streams and 30 submissions a second,
    /// more than a gigabyte a minute of pointless memset — is a cost this layer chose not to have. The
    /// decoder writes what it decodes; the rest of the buffer is never read.
    scratch: Vec<f32>,
}

impl State {
    fn new(streams: usize) -> State {
        State {
            streams: (0..streams).map(|_| None).collect(),
            queued: vec![0; streams],
            results: VecDeque::new(),
            commands: 0,
            dequeued: 0,
            scratch: Vec::new(),
        }
    }
}

/// Lock a connection's state; a poisoned lock is taken as it is.
fn state(c: &Connection) -> MutexGuard<'_, State> {
    c.state.lock().unwrap_or_else(|p| p.into_inner())
}

/// `XApuConnect(input, output, handle)`.
///
/// The arena is ours and the title's for the life of the connection: it puts its packets in it, which is
/// why the address is handed back and why it is zeroed.
///
/// # Safety
///
/// `input`, `output` and `handle` must be the title's, writable where the types say so.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HResult {
    if output.is_null() || handle.is_null() {
        return E_POINTER;
    }
    if input.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: `input` checked non-null.
    let input = unsafe { *input };
    if !(1..=STREAMS_MAX).contains(&input.streams)
        || !(1..=COMMANDS_PER_STREAM_MAX).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    if input.process != DECODE_OPUS {
        // The console refuses a capability it does not have rather than accepting and doing nothing, and
        // so here: a connection that comes back would be expected to decode.
        say(&format!(
            "processing kind {} is not Opus decode and is not implemented",
            input.process
        ));
        return E_NOTIMPL;
    }
    if input.frames_per_output != 0 {
        // A fixed output size per packet is a different contract from the one where the result says how
        // many frames came out.
        return E_INVALIDARG;
    }
    let Ok(layout) = Layout::from_size_align(input.memory as usize, 16) else {
        return E_INVALIDARG;
    };
    // SAFETY: the layout has a non-zero size.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        event::create()
    } else {
        std::ptr::null_mut()
    };
    if input.options & RESULT_EVENT != 0 && event.is_null() {
        // SAFETY: allocated just above with this layout.
        unsafe { std::alloc::dealloc(memory, layout) };
        return E_OUTOFMEMORY;
    }
    let streams = input.streams as usize;
    let connection = Box::new(Connection {
        memory,
        layout,
        event,
        options: input.options,
        per_stream: input.commands_per_stream,
        state: Mutex::new(State::new(streams)),
        since: std::time::Instant::now(),
    });
    // SAFETY: both out pointers checked non-null at the top.
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        handle.write(Box::into_raw(connection));
    }
    println!(
        "xapu: connected, {streams} streams, {} commands per stream, {} KiB arena, options {:#x}",
        input.commands_per_stream,
        input.memory >> 10,
        input.options
    );
    S_OK
}

/// `XApuDisconnect(handle)`. Results the title never dequeued go with it, which is the only answer that
/// cannot leak into a later connection.
///
/// # Safety
///
/// `handle` must come from `XApuConnect` and be disconnected once.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn XApuDisconnect(handle: *mut Connection) -> HResult {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XApuConnect` and disconnected once.
    let connection = unsafe { Box::from_raw(handle) };
    let (undelivered, commands) = {
        let state = state(&connection);
        (state.results.len(), state.commands)
    };
    if undelivered != 0 {
        say(&format!(
            "{undelivered} results never dequeued out of {commands} commands"
        ));
    }
    if !connection.event.is_null() {
        event::close(connection.event);
    }
    // SAFETY: allocated in `XApuConnect` with this layout.
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
    S_OK
}

/// `XApuEnqueueCommand(command, out_total)`.
///
/// The command is completed here, on the calling thread: decoding is faster than the title's submission
/// rate and a thread of our own would only add a handoff and a way to fall behind. The result goes on the
/// queue for the title to dequeue, which is what the protocol expects.
///
/// # Safety
///
/// `handle` must come from `XApuConnect`, and `command` must be a command of one of the five kinds, whose
/// input and output pointers are the title's.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HResult {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: both checked non-null; every command begins with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    let stream = id.stream as usize;
    let mut state = state(connection);
    if stream >= state.streams.len() {
        return E_INVALIDARG;
    }
    if state.queued[stream] >= connection.per_stream {
        // Not a failure to be swallowed: the title has as many results outstanding for this stream as it
        // said it would allow, and must dequeue before submitting more.
        return QUEUE_FULL;
    }
    let mut result = ApuResult {
        id,
        state: 0,
        state_data: 0,
        usec: connection.since.elapsed().as_micros() as u64,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: std::ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: std::ptr::null(),
    };
    match id.kind {
        ACTIVATE => {
            // SAFETY: an activate command is this structure.
            let activate = unsafe { command.cast::<Activate>().read_unaligned() };
            // Read the packed field into a local first: `contains` and `format!` both take references,
            // and a field of a packed structure has no aligned address to reference.
            let channels = activate.channels;
            if state.streams[stream].is_some() {
                result.error = ALREADY_ACTIVE;
            } else if !(1..=2).contains(&channels) {
                result.error = E_INVALIDARG;
            } else {
                match OpusDecoder::new(48_000, channels as usize) {
                    Ok(decoder) => {
                        state.streams[stream] = Some(decoder);
                    }
                    Err(_) => result.error = E_INVALIDARG,
                }
            }
        }
        DEACTIVATE => state.streams[stream] = None,
        RESET => {
            if let Some(decoder) = &mut state.streams[stream] {
                let _ = decoder.reset_state();
            }
        }
        NOTIFY => {}
        PROCESS => {
            // SAFETY: a process command is this structure.
            let process = unsafe { command.cast::<Process>().read_unaligned() };
            // The scratch buffer comes out of the state and goes back, so the decoder and it can both be
            // borrowed at once without the state being borrowed twice.
            let mut scratch = std::mem::take(&mut state.scratch);
            match &mut state.streams[stream] {
                Some(decoder) => decode(decoder, connection.options, &process, &mut result, &mut scratch),
                None => result.error = INVALID_STREAM,
            }
            state.scratch = scratch;
        }
        _ => {
            // No result is queued for a command we do not know: the error code is the answer, and
            // inventing a result would put something in the queue the title is not expecting.
            let kind = id.kind;
            say(&format!("command kind {kind} is not one of the five"));
            return INVALID_COMMAND;
        }
    }
    state.queued[stream] += 1;
    state.commands = state.commands.wrapping_add(1);
    state.results.push_back(result);
    if !total.is_null() {
        // SAFETY: optional out parameter, checked here.
        unsafe { total.write(state.commands) };
    }
    if id.options & SIGNAL != 0 && !connection.event.is_null() {
        event::set(connection.event);
    }
    S_OK
}

/// Decode one packet into the command's output buffer, keeping the frames from `first_frame` on, at most
/// `frame_count` of them and never more than the buffer holds.
///
/// The counts in the result are the counts of what was written. A title reads its output buffer the moment
/// the result arrives, so `frames` larger than the bytes behind it is the title playing stale memory for a
/// length we vouched for.
fn decode(
    decoder: &mut OpusDecoder,
    options: u32,
    command: &Process,
    result: &mut ApuResult,
    scratch: &mut Vec<f32>,
) {
    let channels = decoder.channels();
    result.input = command.input;
    result.input_length = command.input_length;
    result.output = command.output;
    if command.input.is_null() || command.output.is_null() || command.input_length == 0 {
        result.error = E_INVALIDARG;
        return;
    }
    let pitch = command.target_pitch;
    // Zero is a field the title left alone, not a request to freeze the audio — the Wine probe's
    // hand-written command proved how easy that confusion is. Anything else other than 1.0 is a genuine
    // request we do not honour, and is said once.
    if pitch != 1.0 && pitch != 0.0 {
        say(&format!(
            "pitch {pitch} asked for and ignored; audio comes back at normal speed"
        ));
    }
    // SAFETY: the contract says `input` is the title's packet of `input_length` bytes.
    let packet = unsafe { std::slice::from_raw_parts(command.input, command.input_length as usize) };
    let want = MAX_FRAMES * channels;
    if scratch.len() < want {
        scratch.resize(want, 0.0);
    }
    let decoded = match decoder.decode(packet, MAX_FRAMES, scratch) {
        Ok(frames) => frames,
        Err(_) => {
            // A packet that will not decode is reported, not filled with silence and counted as success:
            // the title handles a bad packet, and cannot if we pretend it was fine.
            result.error = BAD_PACKET;
            return;
        }
    };
    let first = (command.first_frame as usize).min(decoded);
    let frames = (decoded - first)
        .min(command.frame_count as usize)
        .min(command.output_length as usize / (4 * channels));
    let kept = &scratch[first * channels..(first + frames) * channels];
    let bytes = frames * channels * 4;
    if bytes > 0 {
        // SAFETY: `output` is non-null and `bytes` is bounded by `output_length` above. Written as bytes
        // because the title's `*mut u8` has no alignment we could rely on.
        let out = unsafe { std::slice::from_raw_parts_mut(command.output, bytes) };
        if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
                left[i] = frame[0].to_le_bytes();
                right[i] = frame[1].to_le_bytes();
            }
        } else {
            for (dst, &sample) in out.as_chunks_mut::<4>().0.iter_mut().zip(kept) {
                *dst = sample.to_le_bytes();
            }
        }
    }
    // After the write, from the write.
    result.frames = frames as u32;
    result.output_length = bytes as u32;
}

/// `XApuDequeueResult(handle, out)`.
///
/// # Safety
///
/// `handle` must come from `XApuConnect`; `out` must be room for one result.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn XApuDequeueResult(
    handle: *mut Connection,
    out: *mut ApuResult,
) -> HResult {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    let mut state = state(unsafe { &*handle });
    let Some(result) = state.results.pop_front() else {
        return PENDING_RESULTS;
    };
    let stream = result.id.stream as usize;
    if let Some(count) = state.queued.get_mut(stream) {
        // Saturating, not a plain subtraction: a title that dequeues something it never queued would wrap
        // the counter to four billion, after which the queue is never full again and the connection's
        // memory grows without bound.
        *count = count.saturating_sub(1);
    }
    state.dequeued = state.dequeued.wrapping_add(1);
    // SAFETY: the title passes room for one result; packed, so written whole.
    unsafe { out.write_unaligned(result) };
    S_OK
}

/// `XApuGetResultCount(handle, out_total)` — how many results are waiting, with the running command count
/// in `out_total`.
///
/// # Safety
///
/// `handle` must come from `XApuConnect`. `out_total` may be null.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    let state = state(unsafe { &*handle });
    if !total.is_null() {
        // SAFETY: optional out parameter, checked here.
        unsafe { total.write(state.commands) };
    }
    state.results.len() as u32
}

static SPOKE: AtomicU32 = AtomicU32::new(0);

/// One line per distinct message, capped, so a title that misuses the queue cannot fill the log.
fn say(what: &str) {
    if SPOKE.fetch_add(1, Ordering::Relaxed) > 32 {
        return;
    }
    println!("xapu: {what}");
}

/// The result event.
///
/// On Windows this is a plain auto-reset event the title waits on. Off Windows there is no such object,
/// and there is no reason to invent a stand-in: the tests run without the option, and a Linux build that
/// was asked for one says so instead of handing back something that would never be signalled.
#[cfg(windows)]
mod event {
    use core::ffi::c_void;

    unsafe extern "system" {
        fn CreateEventW(
            security: *const c_void,
            manual_reset: i32,
            initial: i32,
            name: *const u16,
        ) -> *mut c_void;
        fn SetEvent(handle: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    pub fn create() -> *mut c_void {
        // SAFETY: no security attributes, auto-reset, unnamed.
        unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) }
    }

    pub fn set(handle: *mut c_void) {
        // SAFETY: our own handle.
        unsafe { SetEvent(handle) };
    }

    pub fn close(handle: *mut c_void) {
        // SAFETY: our own handle.
        unsafe { CloseHandle(handle) };
    }
}

#[cfg(not(windows))]
mod event {
    use core::ffi::c_void;

    pub fn create() -> *mut c_void {
        crate::say("a result event was asked for on a platform that has no Win32 events");
        std::ptr::null_mut()
    }

    pub fn set(_handle: *mut c_void) {}

    pub fn close(_handle: *mut c_void) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pointer to any command's header, which is all the API is given: `Activate` and `Process` begin
    /// with a `CommandId` and the kind says which one follows. Written as a macro because every command in
    /// a test is a different structure, and the cast is the same three tokens each time.
    macro_rules! cmd {
        ($e:expr) => {
            &$e as *const _ as *const CommandId
        };
    }

    fn connect(streams: u32, per_stream: u32) -> *mut Connection {
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams,
            commands_per_stream: per_stream,
            memory: 0x1_0000,
            frames_per_output: 0,
            options: 0,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle: *mut Connection = std::ptr::null_mut();
        // SAFETY: our own structures.
        let hr = unsafe { XApuConnect(&input, &mut output, &mut handle) };
        assert_eq!(hr, S_OK);
        assert!(!handle.is_null() && !output.memory.is_null());
        assert!(output.result_event.is_null(), "not asked for");
        handle
    }

    const fn id(kind: u32, stream: u32) -> CommandId {
        CommandId {
            kind,
            stream,
            sequence: 0,
            options: 0,
            context: 0,
        }
    }

    fn activate(stream: u32, channels: u32) -> Activate {
        Activate {
            id: id(ACTIVATE, stream),
            channels,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        }
    }

    /// The error a command's result carries. A separate function because `assert_eq!` borrows both of its
    /// arguments, and a field of a packed result has no aligned address to borrow.
    fn error_after(handle: *mut Connection, command: *const CommandId) -> HResult {
        round_trip(handle, command).error
    }

    /// Enqueue and take the result back, as a title does.
    fn round_trip(handle: *mut Connection, command: *const CommandId) -> ApuResult {
        // SAFETY: our own connection and command.
        assert_eq!(unsafe { XApuEnqueueCommand(handle, command, std::ptr::null_mut()) }, S_OK);
        let mut result = unsafe { std::mem::zeroed::<ApuResult>() };
        // SAFETY: as above.
        assert_eq!(unsafe { XApuDequeueResult(handle, &mut result) }, S_OK);
        result
    }

    #[test]
    fn a_connection_asks_for_numbers_that_mean_something() {
        for (process, streams, per_stream, memory, frames) in [
            (DECODE_OPUS, 0u32, 4u32, 0x1000u32, 0u32),
            (DECODE_OPUS, STREAMS_MAX + 1, 4, 0x1000, 0),
            (DECODE_OPUS, 4, 0, 0x1000, 0),
            (DECODE_OPUS, 4, COMMANDS_PER_STREAM_MAX + 1, 0x1000, 0),
            (DECODE_OPUS, 4, 4, 0, 0),
            (DECODE_OPUS, 4, 4, 0x1000, 512),
        ] {
            let input = ConnectInput {
                process,
                streams,
                commands_per_stream: per_stream,
                memory,
                frames_per_output: frames,
                options: 0,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle: *mut Connection = std::ptr::null_mut();
            // SAFETY: our own structures.
            let hr = unsafe { XApuConnect(&input, &mut output, &mut handle) };
            assert!(hr == E_INVALIDARG, "{process} {streams} {per_stream} {memory} {frames}: {hr:#x}");
            assert!(handle.is_null() && output.memory.is_null());
        }
    }

    #[test]
    fn a_processing_kind_we_do_not_have_is_refused_by_name() {
        let input = ConnectInput {
            process: 7,
            streams: 4,
            commands_per_stream: 4,
            memory: 0x1_0000,
            frames_per_output: 0,
            options: 0,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle: *mut Connection = std::ptr::null_mut();
        // SAFETY: our own structures.
        assert_eq!(unsafe { XApuConnect(&input, &mut output, &mut handle) }, E_NOTIMPL);
        assert!(handle.is_null(), "a refusal must not hand out a connection");
        // SAFETY: nulls, which is the case under test.
        assert_eq!(unsafe { XApuConnect(&input, std::ptr::null_mut(), std::ptr::null_mut()) }, E_POINTER);
    }

    #[test]
    fn activating_a_stream_twice_and_decoding_on_one_that_is_not_active_are_both_reported() {
        let handle = connect(2, 4);
        // SAFETY: our own connection.
        assert_eq!(error_after(handle, cmd!(activate(0, 2))), S_OK);
        // SAFETY: as above.
        assert_eq!(error_after(handle, cmd!(activate(0, 2))), ALREADY_ACTIVE);
        // Stream 1 was never activated.
        let process = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 480,
            input_length: 40,
            input: std::ptr::null(),
            output_length: 4096,
            output: std::ptr::null_mut(),
        };
        // SAFETY: as above.
        assert_eq!(error_after(handle, cmd!(process)), INVALID_STREAM);
        // Three channels is not a thing this decoder opens.
        // SAFETY: as above.
        assert_eq!(error_after(handle, cmd!(activate(1, 3))), E_INVALIDARG);
        // An unknown kind is refused at the call, with no result queued.
        let mut total = 0u32;
        // SAFETY: as above.
        assert_eq!(
            unsafe { XApuEnqueueCommand(handle, cmd!(id(99, 0)), &mut total) },
            INVALID_COMMAND
        );
        // SAFETY: as above.
        assert_eq!(unsafe { XApuGetResultCount(handle, &mut total) }, 0, "nothing was queued");
        // SAFETY: our own connection.
        assert_eq!(unsafe { XApuDisconnect(handle) }, S_OK);
    }

    #[test]
    fn the_queue_holds_the_depth_the_title_asked_for() {
        let handle = connect(1, 2);
        // SAFETY: our own connection.
        assert_eq!(unsafe { XApuEnqueueCommand(handle, cmd!(activate(0, 1)), std::ptr::null_mut()) }, S_OK);
        let mut out = [0u8; 64];
        let process = Process {
            id: id(PROCESS, 0),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 0,
            input_length: 2,
            input: b"\xff\xff".as_ptr(),
            output_length: out.len() as u32,
            output: out.as_mut_ptr(),
        };
        // SAFETY: our own connection, and the packet and buffer above.
        assert_eq!(unsafe { XApuEnqueueCommand(handle, cmd!(process), std::ptr::null_mut()) }, S_OK);
        // SAFETY: as above.
        assert_eq!(
            unsafe { XApuEnqueueCommand(handle, cmd!(process), std::ptr::null_mut()) },
            QUEUE_FULL,
            "two commands were the depth asked for"
        );
        // SAFETY: as above.
        assert_eq!(unsafe { XApuGetResultCount(handle, std::ptr::null_mut()) }, 2);
        // Dequeueing one makes room for another.
        let mut result = unsafe { std::mem::zeroed::<ApuResult>() };
        // SAFETY: our own connection and room for one result.
        assert_eq!(unsafe { XApuDequeueResult(handle, &mut result) }, S_OK);
        // SAFETY: as above.
        assert_eq!(unsafe { XApuEnqueueCommand(handle, cmd!(process), std::ptr::null_mut()) }, S_OK);
        // SAFETY: as above.
        assert_eq!(unsafe { XApuDisconnect(handle) }, S_OK);
    }

    #[test]
    fn a_valid_packet_decodes_and_the_result_counts_only_what_was_written() {
        let handle = connect(1, 8);
        // SAFETY: our own connection.
        assert_eq!(error_after(handle, cmd!(activate(0, 2))), S_OK);
        // An all-zero packet is not garbage. In Opus the silence padding is real bits, so this decodes to
        // a 10 ms block of near-silence — and it is the one packet that can be made on this machine
        // without an encoder. It is enough to show the decode path runs end to end rather than only its
        // plumbing: bytes in, samples out, counts that match.
        let packet = [0u8; 32];
        let mut out = vec![7.0f32; 5760 * 2];
        let process = Process {
            id: id(PROCESS, 0),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 5760,
            input_length: packet.len() as u32,
            input: packet.as_ptr(),
            output_length: (out.len() * 4) as u32,
            output: out.as_mut_ptr().cast(),
        };
        // SAFETY: our own connection, packet and buffer.
        let result = round_trip(handle, cmd!(process));
        let (error, frames, written) = (result.error, result.frames, result.output_length);
        assert_eq!(error, S_OK);
        assert_eq!(frames, 480, "10 ms at 48 kHz");
        assert_eq!(written, 480 * 2 * 4, "stereo, float32");
        assert!(
            out[..(frames as usize) * 2].iter().all(|&s| s.abs() < 0.01),
            "a silent packet came back as something else"
        );
        assert!(
            out[(frames as usize) * 2..].iter().all(|&s| s == 7.0),
            "nothing past the count was touched"
        );

        // A smaller `frame_count` stops early, which is how the title takes a slice of a packet.
        let mut slice = vec![7.0f32; 5760 * 2];
        let process = Process {
            frame_count: 100,
            output_length: (slice.len() * 4) as u32,
            output: slice.as_mut_ptr().cast(),
            ..process
        };
        // SAFETY: as above.
        let result = round_trip(handle, cmd!(process));
        let (frames, written) = (result.frames, result.output_length);
        assert_eq!((frames, written), (100, 100 * 2 * 4));
        assert!(slice[(100 * 2)..].iter().all(|&s| s == 7.0));

        // A buffer smaller than the packet clamps to what fits, rather than writing past it.
        let mut small = vec![7.0f32; 16];
        let process = Process {
            frame_count: 5760,
            output_length: (small.len() * 4) as u32,
            output: small.as_mut_ptr().cast(),
            ..process
        };
        // SAFETY: as above.
        let result = round_trip(handle, cmd!(process));
        let (frames, written) = (result.frames, result.output_length);
        // The buffer holds 16 floats — 64 bytes — which at stereo float32 is eight frames.
        assert_eq!(frames, 8, "the packet is longer than the buffer and was clamped to it");
        assert_eq!(written, (small.len() * 4) as u32);
        assert!(small.iter().all(|&s| s.abs() < 0.01), "the whole little buffer was written");
        // SAFETY: our own connection.
        assert_eq!(unsafe { XApuDisconnect(handle) }, S_OK);
    }

    #[test]
    fn a_packet_that_is_not_opus_is_refused_and_nothing_is_claimed() {
        let handle = connect(1, 4);
        // SAFETY: our own connection.
        assert_eq!(error_after(handle, cmd!(activate(0, 2))), S_OK);
        // `0xFF` is not a valid packet under any Opus framing. Two tempting choices would not have tested
        // this: all zeros is a valid *silent* packet, and a sentence of ASCII happens to present a TOC byte
        // the decoder is willing to run with. Both were found by running them, and both are worth knowing
        // before someone reads this test and thinks the decoder is lenient about garbage in general — it is
        // lenient about some, and the title gets whatever it decides in those cases, which is its decoder's
        // behaviour and not something this file overrides.
        let junk = [0xFFu8; 32];
        let mut out = vec![7.0f32; 512 * 2];
        let process = Process {
            id: id(PROCESS, 0),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 512,
            input_length: junk.len() as u32,
            input: junk.as_ptr(),
            output_length: (out.len() * 4) as u32,
            output: out.as_mut_ptr().cast(),
        };
        // SAFETY: our own connection, bytes and buffer.
        let result = round_trip(handle, cmd!(process));
        let (error, frames, written) = (result.error, result.frames, result.output_length);
        assert_eq!(error, BAD_PACKET, "silence here would be the title playing garbage as audio");
        assert_eq!((frames, written), (0, 0), "nothing was written, so nothing is claimed");
        assert!(out.iter().all(|&s| s == 7.0), "the output buffer is exactly as it was handed to us");
        // SAFETY: our own connection.
        assert_eq!(unsafe { XApuDisconnect(handle) }, S_OK);
    }

    #[test]
    fn dequeuing_what_was_never_queued_does_not_open_the_queue_wide() {
        let handle = connect(1, 2);
        let mut result = unsafe { std::mem::zeroed::<ApuResult>() };
        // SAFETY: our own connection and room for a result.
        assert_eq!(unsafe { XApuDequeueResult(handle, &mut result) }, PENDING_RESULTS);
        // Queue one, dequeue it, and dequeue again: the second must not touch the counter.
        // SAFETY: our own connection.
        assert_eq!(unsafe { XApuEnqueueCommand(handle, cmd!(activate(0, 1)), std::ptr::null_mut()) }, S_OK);
        // SAFETY: as above.
        assert_eq!(unsafe { XApuDequeueResult(handle, &mut result) }, S_OK);
        // SAFETY: as above.
        assert_eq!(unsafe { XApuDequeueResult(handle, &mut result) }, PENDING_RESULTS);
        // Two fit, and only two.
        for _ in 0..2 {
            // SAFETY: as above.
            assert_eq!(unsafe { XApuEnqueueCommand(handle, cmd!(activate(0, 1)), std::ptr::null_mut()) }, S_OK);
        }
        // SAFETY: as above.
        assert_eq!(
            unsafe { XApuEnqueueCommand(handle, cmd!(activate(0, 1)), std::ptr::null_mut()) },
            QUEUE_FULL,
            "the counter wrapped, and the limit is gone"
        );
        // SAFETY: as above.
        assert_eq!(unsafe { XApuDisconnect(handle) }, S_OK);
    }

    #[test]
    fn a_stream_can_be_reset_and_stopped_and_a_null_handle_is_answered() {
        let handle = connect(1, 4);
        // SAFETY: our own connection.
        assert_eq!(error_after(handle, cmd!(activate(0, 2))), S_OK);
        // SAFETY: as above.
        assert_eq!(error_after(handle, cmd!(id(RESET, 0))), S_OK);
        // SAFETY: as above.
        assert_eq!(error_after(handle, cmd!(id(NOTIFY, 0))), S_OK);
        // SAFETY: as above.
        assert_eq!(error_after(handle, cmd!(id(DEACTIVATE, 0))), S_OK);
        // After deactivation a packet has no decoder to go to.
        let process = Process {
            id: id(PROCESS, 0),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 480,
            input_length: 8,
            input: b"12345678".as_ptr(),
            output_length: 1024,
            output: std::ptr::null_mut(),
        };
        // SAFETY: as above.
        assert_eq!(error_after(handle, cmd!(process)), INVALID_STREAM);
        // A stream number outside what was asked for is the title's error at the call, not a result.
        // SAFETY: as above.
        assert_eq!(
            unsafe { XApuEnqueueCommand(handle, cmd!(id(ACTIVATE, 5)), std::ptr::null_mut()) },
            E_INVALIDARG
        );
        // SAFETY: nulls, which is the case under test.
        assert_eq!(unsafe { XApuDisconnect(std::ptr::null_mut()) }, E_INVALIDARG);
        // SAFETY: as above.
        assert_eq!(unsafe { XApuDequeueResult(std::ptr::null_mut(), std::ptr::null_mut()) }, E_INVALIDARG);
        // SAFETY: as above.
        assert_eq!(unsafe { XApuGetResultCount(std::ptr::null_mut(), std::ptr::null_mut()) }, 0);
        // SAFETY: our own connection.
        assert_eq!(unsafe { XApuDisconnect(handle) }, S_OK);
    }
}
