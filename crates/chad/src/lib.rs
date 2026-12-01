//! `chad.dll` — the console's audio DSP: streams that convolve a block of samples with an impulse
//! response, or run another block transform, on a coprocessor.
//!
//! # What the title does, and therefore what this file must get right
//!
//! It connects once, handing over a memory block for the DSP's own use; activates streams, each of which
//! comes with a **status block it polls**; and submits one command per audio block. The status block is
//! the whole protocol:
//!
//! ```text
//! 0x00  submitted   commands taken
//! 0x04  completed   the ticket of the last finished command
//! 0x08  reserved
//! 0x0c  result      the HRESULT of that command
//! ```
//!
//! The title checks `completed` one block later and treats a command that has not finished by then as an
//! overrun. Two things follow, and they are why this module is written out rather than stubbed: the
//! order the words are written in, and the answer to "is a stream slot free".
//!
//! # Why `result` is written before `completed`
//!
//! `completed` is the publication flag — it is the word a polling thread reads to decide it may look at
//! the others. Writing it first would let that thread see a new ticket beside an old `result`, which
//! reads as a command that failed when it succeeded, or the reverse, once every few thousand blocks:
//! exactly the class of bug that never reproduces. The writes are volatile so the compiler cannot
//! reorder them, and the order is `submitted`, `result`, then `completed`.
//!
//! # What is not computed, and what that costs
//!
//! The transforms are not done. The hardware takes impulse responses already in its own partitioned
//! frequency-domain layout, which nobody has documented, so there is no input format to compute from.
//! Outputs are **silence**: whatever the title mixes out of this coprocessor comes back dry, so reverb
//! and the other convolution effects are absent. That is a stated loss rather than a silent one — the
//! difference between an audio bug at first launch and one three minutes in with nothing in the log.
//!
//! Commands complete **when submitted**. That is what keeps the title's overrun check quiet, and it is
//! honest only because the work is not done: a real implementation completes a block later, and the same
//! three writes move to whichever thread finishes it.
//!
//! # The calling convention, and why `extern "system"` is right here
//!
//! `extern "system"` is the Windows convention on a Windows target and the host's on Linux, which is
//! precisely what each side wants: the title calls these through an import table on Windows, and the
//! tests below call them directly on Linux. That the convention is genuinely correct in the built image
//! is not assumed — it is re-proven per DLL by running the image, the way `crates/xmem` and
//! `crates/com` do under Wine.
//!
//! # The rule
//!
//! Nothing here may panic; the caller is Windows, and a panic that cannot unwind through it aborts the
//! title's process. Every path returns an `HRESULT`.

// The names are the API's, spelled as the title's import table spells them.
#![allow(non_snake_case)]

use core::ffi::c_void;
use std::sync::Mutex;

/// A Windows `HRESULT`.
pub type HResult = i32;

const S_OK: HResult = 0;
const E_POINTER: HResult = 0x8000_4003_u32 as i32;
const E_INVALIDARG: HResult = 0x8007_0057_u32 as i32;
const E_OUTOFMEMORY: HResult = 0x8007_000E_u32 as i32;

/// Block sizes the console accepts. A block is 256 or 512 frames in the audio paths anyone has
/// measured; the bound below is generous rather than tight, and its only job is to stop a corrupt
/// descriptor from making this file zero a gigabyte of somebody's memory.
const FRAMES_MAX: u32 = 8192;
/// What `ir_seconds` may be, from the range a connection accepts.
const IR_SECONDS_MAX: u32 = 0x80;
/// The arena must be an arena: at least 64 KiB, at most just under 512 MiB.
const BASE_MIN: u32 = 0x1_0000;
const BASE_MAX: u32 = 0x1F40_0000;
/// Streams and channels, as the console caps them at connect.
const STREAMS_MAX: u32 = 0x100;
const CHANNELS_MAX: u32 = 2;

/// What activation describes.
///
/// `packed` because the title writes this field by field and expects no padding: allowing an alignment
/// gap before `ir` would read the impulse-response pointer out of the wrong eight bytes and then follow
/// it, which is a crash with a stack full of plausible-looking arguments.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy, Default)]
pub struct StreamDesc {
    pub kind: u32,
    pub options: u32,
    pub frames: u32,
    pub channels: u32,
    pub ir_floats: u32,
    pub ir: *const f32,
}

const _: () = assert!(std::mem::size_of::<StreamDesc>() == 28);

/// The status block a stream's owner polls. See the module comment for the write order.
#[repr(C)]
#[derive(Debug, Default)]
pub struct Status {
    pub submitted: u32,
    pub completed: u32,
    pub reserved: u32,
    pub result: HResult,
}

const _: () = assert!(std::mem::size_of::<Status>() == 16);
const _: () = assert!(std::mem::offset_of!(Status, completed) == 0x04);
const _: () = assert!(std::mem::offset_of!(Status, result) == 0x0c);

/// One block of work.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct Command {
    pub gains: [f32; 2],
    pub input: *const f32,
    pub output: *mut f32,
    pub reserved: u64,
}

const _: () = assert!(std::mem::size_of::<Command>() == 32);

/// A connection: what the title was promised, and how many promised slots are in use.
pub struct Dsp {
    max_streams: u32,
    /// The channel limit from connect, honoured on every activation. A title that was told one channel
    /// and activates two is either buggy or probing, and the honest answer is to refuse the descriptor
    /// rather than hand back a stream that is not what was agreed.
    max_channels: u32,
    active: Mutex<u32>,
}

/// A stream, holding the status block the title polls. The block is boxed so its address stays put: the
/// title keeps that pointer for the life of the stream and reads it from another thread.
pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    status: Box<Status>,
}

// SAFETY: `Dsp`'s only mutable state is behind a `Mutex`, and `Stream`'s is a boxed block shared with
// the title's polling thread by agreement. Pointers from `Box::into_raw` cross threads here by design —
// that is what a coprocessor interface is.
unsafe impl Send for Dsp {}
unsafe impl Sync for Dsp {}
unsafe impl Send for Stream {}

/// Whether a descriptor describes a block this file can honour.
fn valid(desc: &StreamDesc, max_channels: u32) -> bool {
    desc.frames != 0
        && desc.frames <= FRAMES_MAX
        && desc.channels != 0
        && desc.channels <= max_channels
        // An impulse response is either absent or a plausible number of floats; 16 M floats is 64 MiB,
        // past anything a stream could hold.
        && desc.ir_floats <= 16 << 20
        && (desc.ir_floats == 0 || !desc.ir.is_null())
}

/// `XDspConnectWithMaximumStreamLimit(base, base_length, ir_seconds, max_streams, max_channels, out)`.
///
/// The ranges are the console's: `base` is the arena the DSP carves its own state out of, and a title
/// passing a nonsense size is passing something that is not an arena. Nothing here reads the arena — the
/// DSP's own state is ours — so `base` is checked for null and for a plausible length, not for contents.
///
/// # Safety
///
/// `base` must name `base_length` bytes of the title's memory, and `out` must be room for one pointer.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HResult {
    if base.is_null()
        || !(BASE_MIN..=BASE_MAX).contains(&base_length)
        || ir_seconds > IR_SECONDS_MAX
        || max_streams > STREAMS_MAX
        || max_channels > CHANNELS_MAX
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    say(&format!(
        "connected: arena {base_length:#x} bytes, {ir_seconds} s impulse response, {max_streams} streams, {max_channels} channels"
    ));
    // SAFETY: `out` checked non-null above.
    unsafe {
        out.write(Box::into_raw(Box::new(Dsp {
            max_streams,
            max_channels,
            active: Mutex::new(0),
        })))
    };
    S_OK
}

/// `XDspActivate(dsp, desc, out_status, out_stream)`.
///
/// The status block handed back lives as long as the stream, which is what the title's polling thread
/// assumes. A slot is taken here and returned by `XDspDeactivate`. A poisoned slot count is read as it
/// is rather than panicked on: a wrong count is survivable, an abort is not.
///
/// # Safety
///
/// `dsp` must come from a connect call, `desc` must be the title's descriptor, and both out pointers
/// must be room for one pointer.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HResult {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: both checked non-null above.
    let desc = unsafe { *desc };
    // SAFETY: a connection from connect; `max_channels` is immutable after connect.
    let max_channels = unsafe { (*dsp).max_channels };
    if !valid(&desc, max_channels) {
        // Every refusal empties both out slots. A title that reads the stream pointer without
        // checking the HRESULT must find nothing there, not whatever its variable held before the
        // call — the same rule the device's refusals follow.
        // SAFETY: both checked non-null at the top of the function.
        unsafe {
            status.write(std::ptr::null());
            stream.write(std::ptr::null_mut());
        }
        let (frames, channels, ir_floats) = (desc.frames, desc.channels, desc.ir_floats);
        say(&format!(
            "descriptor refused: {frames} frames x {channels} channels, {ir_floats} impulse floats (limit {max_channels} channels, {FRAMES_MAX} frames)"
        ));
        return E_INVALIDARG;
    }
    {
        // SAFETY: a connection from connect.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|p| p.into_inner());
        if *active >= dsp.max_streams {
            // The title reads this as "no slots", backs off, and keeps mixing without the effect. The
            // one place the limit is real rather than advisory.
        // Every refusal empties both out slots. A title that reads the stream pointer without
        // checking the HRESULT must find nothing there, not whatever its variable held before the
        // call — the same rule the device's refusals follow.
        // SAFETY: both checked non-null at the top of the function.
        unsafe {
            status.write(std::ptr::null());
            stream.write(std::ptr::null_mut());
        }
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    let new = Box::new(Stream {
        dsp,
        frames: desc.frames,
        channels: desc.channels,
        status: Box::new(Status::default()),
    });
    // SAFETY: both out pointers checked non-null; the boxed status does not move while the stream lives.
    unsafe {
        status.write(&*new.status);
        stream.write(Box::into_raw(new));
    }
    S_OK
}

/// `XDspDeactivate(stream)`. The slot goes back, and the status block goes with the stream — a title
/// that polls it afterwards is reading freed memory, which is the title's bug and the reason the
/// protocol has a deactivate at all.
///
/// # Safety
///
/// `stream` must come from `XDspActivate` and be deactivated at most once.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn XDspDeactivate(stream: *mut Stream) -> HResult {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by activate and deactivated once — that is the contract.
    let stream = unsafe { Box::from_raw(stream) };
    // SAFETY: the connection outlives its streams, which the title's shutdown order guarantees.
    let dsp = unsafe { &*stream.dsp };
    let mut active = dsp.active.lock().unwrap_or_else(|p| p.into_inner());
    // A count already at zero stays there instead of wrapping: a double deactivate must not hand out one
    // slot too many later, which would let a title exceed what it was promised.
    *active = active.saturating_sub(1);
    S_OK
}

/// `XDspSubmitCommand(stream, command, out_ticket)` — completes at once, with silence as the output.
///
/// # Safety
///
/// `stream` must come from `XDspActivate`, and `command` must be the title's command block whose
/// `output` is either null or holds `frames * channels` floats.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HResult {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: both checked non-null above; one is a stream we made, the other the title's command.
    let (stream, command) = unsafe { (&mut *stream, &*command) };
    if !command.output.is_null() {
        let samples = (stream.frames as usize) * (stream.channels as usize);
        // SAFETY: the contract says the output holds one block of this stream, and `frames` and
        // `channels` were bounded at activation, so this cannot run past the title's buffer.
        unsafe { std::ptr::write_bytes(command.output, 0, samples) };
    }
    let next = stream.status.submitted.wrapping_add(1);
    // The order is the contract: `submitted` and `result` first, `completed` last, because `completed`
    // is what a polling thread reads to decide it may read the rest. See the module comment.
    // SAFETY: the status block is shared with the title's threads by design; volatile keeps the
    // sequence intact.
    unsafe {
        std::ptr::write_volatile(&mut stream.status.submitted, next);
        std::ptr::write_volatile(&mut stream.status.result, S_OK);
        std::ptr::write_volatile(&mut stream.status.completed, next);
    }
    if !ticket.is_null() {
        // SAFETY: optional out parameter, checked non-null here.
        unsafe { ticket.write(next) };
    }
    S_OK
}

/// `XDspDisconnect(dsp)`. Streams are expected to be deactivated first; if they are not, the slots they
/// held go with the connection, which is the only answer left that cannot leak into a later one.
///
/// # Safety
///
/// `dsp` must come from a connect call and be disconnected once.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HResult {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by connect and disconnected once.
    let dsp = unsafe { Box::from_raw(dsp) };
    let active = *dsp.active.lock().unwrap_or_else(|p| p.into_inner());
    if active != 0 {
        say(&format!("{active} streams were still active at disconnect"));
    }
    S_OK
}

/// How many stream slots are in use. For tests, and for a log line at shutdown.
pub fn active_streams(dsp: &Dsp) -> u32 {
    *dsp.active.lock().unwrap_or_else(|p| p.into_inner())
}

/// One line per distinct message, so a title that reconnects every level load does not fill the log.
fn say(what: &str) {
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    let text = what.to_string();
    if !seen.contains(&text) {
        seen.push(text.clone());
        println!("chad: {text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A connection with a real arena behind it, as the title makes one. The arena comes back with the
    /// connection so the caller keeps it alive: it is the title's memory, not ours.
    fn connect_with(streams: u32, channels: u32) -> (*mut Dsp, Vec<u8>) {
        let mut arena = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        // SAFETY: our own arena and our own slot.
        let hr = unsafe {
            XDspConnectWithMaximumStreamLimit(
                arena.as_mut_ptr().cast(),
                0x1_0000,
                2,
                streams,
                channels,
                &mut dsp,
            )
        };
        assert_eq!(hr, S_OK);
        (dsp, arena)
    }

    const fn desc(frames: u32, channels: u32) -> StreamDesc {
        StreamDesc {
            kind: 1,
            options: 0,
            frames,
            channels,
            ir_floats: 0,
            ir: std::ptr::null(),
        }
    }

    #[test]
    fn a_connection_that_is_not_an_arena_is_refused() {
        let (dsp_good, mut arena) = connect_with(1, 1);
        let base = arena.as_mut_ptr().cast::<c_void>();
        let mut dsp = std::ptr::null_mut();
        // SAFETY: our own memory; each case is one argument out of range.
        let cases = [
            (std::ptr::null_mut(), 0x1_0000, 2u32, 4u32, 1u32),
            (base, 0xfff, 2, 4, 1),
            (base, 0x1_0000, IR_SECONDS_MAX + 1, 4, 1),
            (base, 0x1_0000, 2, STREAMS_MAX + 1, 1),
            (base, 0x1_0000, 2, 4, CHANNELS_MAX + 1),
        ];
        for (b, len, ir, streams, channels) in cases {
            assert_eq!(
                unsafe {
                    XDspConnectWithMaximumStreamLimit(b, len, ir, streams, channels, &mut dsp)
                },
                E_INVALIDARG,
                "{b:p} {len} {ir} {streams} {channels}"
            );
        }
        // SAFETY: a null out pointer.
        assert_eq!(
            unsafe {
                XDspConnectWithMaximumStreamLimit(base, 0x1_0000, 2, 4, 1, std::ptr::null_mut())
            },
            E_POINTER
        );
        // SAFETY: our own connection.
        assert_eq!(unsafe { XDspDisconnect(dsp_good) }, S_OK);
    }

    #[test]
    fn the_status_block_is_the_sixteen_bytes_the_title_polls() {
        let s = Status::default();
        assert_eq!(std::ptr::addr_of!(s.completed) as usize - std::ptr::addr_of!(s) as usize, 4);
        assert_eq!(std::ptr::addr_of!(s.result) as usize - std::ptr::addr_of!(s) as usize, 12);
    }

    #[test]
    fn a_submitted_command_returns_silence_and_a_completed_ticket() {
        let (dsp, _arena) = connect_with(4, 2);
        let mut status: *const Status = std::ptr::null();
        let mut stream: *mut Stream = std::ptr::null_mut();
        // SAFETY: our own connection, descriptor and slots.
        assert_eq!(unsafe { XDspActivate(dsp, &desc(256, 2), &mut status, &mut stream) }, S_OK);
        assert!(!status.is_null() && !stream.is_null());
        // SAFETY: the status block belongs to the live stream.
        assert_eq!(unsafe { (*status).completed }, 0);

        // An output block full of noise, which the command must erase.
        let mut out = vec![1.0f32; 256 * 2];
        let command = Command {
            gains: [1.0, 1.0],
            input: std::ptr::null(),
            output: out.as_mut_ptr(),
            reserved: 0,
        };
        let mut ticket = 0u32;
        // SAFETY: our own stream, command and buffer.
        assert_eq!(unsafe { XDspSubmitCommand(stream, &command, &mut ticket) }, S_OK);
        assert!(out.iter().all(|&s| s == 0.0), "the output is silence, not the title's own input");
        assert_eq!(ticket, 1);
        // SAFETY: the status block is still the live stream's.
        let seen = unsafe { ((*status).submitted, (*status).completed, (*status).result) };
        assert_eq!(seen, (1, 1, S_OK));

        // A second command advances both counters together; the title's overrun check compares them.
        // SAFETY: as above.
        assert_eq!(unsafe { XDspSubmitCommand(stream, &command, std::ptr::null_mut()) }, S_OK);
        // SAFETY: as above.
        let seen = unsafe { ((*status).submitted, (*status).completed) };
        assert_eq!(seen, (2, 2), "a null ticket is optional and must not skip the count");

        // SAFETY: our own stream and connection.
        assert_eq!(unsafe { XDspDeactivate(stream) }, S_OK);
        assert_eq!(unsafe { XDspDisconnect(dsp) }, S_OK);
    }

    #[test]
    fn the_stream_limit_is_real_and_a_slot_comes_back() {
        let (dsp, _arena) = connect_with(2, 2);
        let mut status = std::ptr::null();
        let mut first: *mut Stream = std::ptr::null_mut();
        let mut second: *mut Stream = std::ptr::null_mut();
        let mut third: *mut Stream = std::ptr::without_provenance_mut(0x1);
        // SAFETY: our own connection and slots.
        unsafe {
            assert_eq!(XDspActivate(dsp, &desc(512, 2), &mut status, &mut first), S_OK);
            assert_eq!(XDspActivate(dsp, &desc(512, 2), &mut status, &mut second), S_OK);
            assert_eq!(XDspActivate(dsp, &desc(512, 2), &mut status, &mut third), E_OUTOFMEMORY);
            assert!(third.is_null(), "a refusal must not hand out a half-made stream");
            assert_eq!(active_streams(&*dsp), 2);
            assert_eq!(XDspDeactivate(first), S_OK);
            assert_eq!(active_streams(&*dsp), 1);
            assert_eq!(XDspActivate(dsp, &desc(512, 2), &mut status, &mut third), S_OK);
            assert_eq!(XDspDeactivate(third), S_OK);
            // A null stream is refused and changes nothing.
            let before = active_streams(&*dsp);
            assert_eq!(XDspDeactivate(std::ptr::null_mut()), E_INVALIDARG);
            assert_eq!(active_streams(&*dsp), before);
            assert_eq!(XDspDeactivate(second), S_OK);
            assert_eq!(active_streams(&*dsp), 0);
            assert_eq!(XDspDisconnect(dsp), S_OK);
        }
    }

    #[test]
    fn a_descriptor_beyond_what_was_agreed_is_refused() {
        let (dsp, _arena) = connect_with(1, 1);
        let mut status = std::ptr::null();
        let mut stream: *mut Stream = std::ptr::null_mut();
        // Stereo on a connection that promised one channel.
        // SAFETY: our own connection and slots.
        assert_eq!(unsafe { XDspActivate(dsp, &desc(256, 2), &mut status, &mut stream) }, E_INVALIDARG);
        // Zero frames makes the silence write nothing and the block meaningless.
        // SAFETY: as above.
        assert_eq!(unsafe { XDspActivate(dsp, &desc(0, 1), &mut status, &mut stream) }, E_INVALIDARG);
        // Past the bound, where a mistake would zero a very large buffer.
        // SAFETY: as above.
        assert_eq!(
            unsafe { XDspActivate(dsp, &desc(FRAMES_MAX + 1, 1), &mut status, &mut stream) },
            E_INVALIDARG
        );
        // An impulse response counted but not supplied.
        let ghost = StreamDesc {
            ir_floats: 1024,
            ..desc(256, 1)
        };
        // SAFETY: as above.
        assert_eq!(unsafe { XDspActivate(dsp, &ghost, &mut status, &mut stream) }, E_INVALIDARG);
        assert!(stream.is_null());
        // SAFETY: our own connection.
        assert_eq!(unsafe { XDspDisconnect(dsp) }, S_OK);
    }

    #[test]
    fn nulls_are_answered_without_anything_being_read_or_written() {
        let mut status: *const Status = std::ptr::without_provenance_mut(0x1);
        let mut stream: *mut Stream = std::ptr::without_provenance_mut(0x2);
        // SAFETY: nulls, which is the case under test.
        assert_eq!(
            unsafe { XDspActivate(std::ptr::null_mut(), &desc(1, 1), &mut status, &mut stream) },
            E_INVALIDARG
        );
        assert_eq!(
            status,
            std::ptr::without_provenance_mut(0x1),
            "the caller's slot is untouched"
        );
        // SAFETY: as above.
        assert_eq!(
            unsafe { XDspActivate(std::ptr::null_mut(), &desc(1, 1), std::ptr::null_mut(), &mut stream) },
            E_POINTER
        );
        // SAFETY: as above.
        assert_eq!(
            unsafe { XDspSubmitCommand(std::ptr::null_mut(), std::ptr::null(), std::ptr::null_mut()) },
            E_INVALIDARG
        );
        // SAFETY: as above.
        assert_eq!(unsafe { XDspDisconnect(std::ptr::null_mut()) }, E_INVALIDARG);
    }

    #[test]
    fn tickets_wrap_without_making_the_protocol_lie() {
        // The ticket is what the title compares when it asks "has this finished", so wrapping must keep
        // `completed == submitted` rather than saturate at a value that reads as a stalled stream.
        let (dsp, _arena) = connect_with(1, 1);
        let mut status = std::ptr::null();
        let mut stream: *mut Stream = std::ptr::null_mut();
        // SAFETY: our own connection and slots.
        unsafe {
            assert_eq!(XDspActivate(dsp, &desc(1, 1), &mut status, &mut stream), S_OK);
            (*stream).status.submitted = u32::MAX;
            let command = Command {
                gains: [0.0, 0.0],
                input: std::ptr::null(),
                output: std::ptr::null_mut(),
                reserved: 0,
            };
            let mut ticket = u32::MAX;
            assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
            assert_eq!(ticket, 0, "the ticket wrapped");
            assert_eq!((*status).submitted, 0);
            assert_eq!((*status).completed, 0, "and the completion followed it, so no overrun");
            assert_eq!(XDspDeactivate(stream), S_OK);
            assert_eq!(XDspDisconnect(dsp), S_OK);
        }
    }
}
