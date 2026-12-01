//! `xg_xs.dll` — the console's texture layout library, and the one answer in it that decides how
//! much memory the layer has to copy.
//!
//! The title imports two functions: `XGSuggestSwizzleMode` and `XGCreateTextureComputer`. It calls
//! the first when it creates a texture whose layout it has not already fixed, and **uses the answer**
//! in the `layout` field of the description it hands `D3D12`. That makes this the cheapest place in
//! the whole layer to delete work: a texture the title agrees to make linear can be written straight
//! into host memory the card samples, and no upload copy exists for it. A texture the title makes
//! tiled has to be laid out by someone, and that someone is us, on every byte.
//!
//! # The policy, and why it is not "everything linear"
//!
//! `spike/uma-probe.c` measured this driver: a `SAMPLED` image over a host allocation is creatable
//! with **linear** tiling, and **optimal tiling over host memory is refused** — optimal asks for
//! memory types the host allocation cannot offer. So linear is not a preference here, it is the only
//! layout that exists on the side of the boundary we want the data on.
//!
//! But render targets and depth buffers are not sampled-from-host-memory resources. The card writes
//! them, it wants them tiled, and pushing them into host memory would fight the driver rather than
//! use it. So the answer differs by what the texture is for:
//!
//! | The texture | Answer | Why |
//! |---|---|---|
//! | 1D | linear | the console library says so too |
//! | render target or depth | the console's mode | the card owns it, and it lives in card memory |
//! | anything else — the streamed assets | **linear** | host-backed, sampled directly, no upload copy |
//!
//! The last row is where the measured 51.6 ms of copies lives.
//!
//! # What is not yet here
//!
//! `XGCreateTextureComputer` is refused rather than faked. A computer is the texture layout library:
//! mip and slice offsets, block sizes for every compressed format, and the copy in and out of a
//! subresource. Getting any of it wrong does not fail, it produces scrambled pixels three minutes
//! later, so it is a thing to build properly and not a thing to stub. See `docs/uma.md`.
//!
//! # The encoding is inferred, and said so
//!
//! The `layout` field of the console's `D3D12_RESOURCE_DESC` carries `0x100 | mode`. That shape comes
//! from one implementation that runs this title, not from a Microsoft header, and the mode values are
//! what that implementation's enum says. Until the title has run, the honest position is: the answer
//! is logged once per distinct question, so the first ordinary log says whether the title accepted
//! what we said or overrode it.

// The names are the API's, spelled as the title's import table spells them.
#![allow(non_snake_case)]

use std::sync::atomic::{AtomicBool, Ordering};

/// A Windows `HRESULT`.
pub type HResult = i32;

const S_OK: HResult = 0;
const E_INVALIDARG: HResult = 0x8007_0057_u32 as i32;
const E_NOTIMPL: HResult = 0x8000_4001_u32 as i32;

/// `D3D12_RESOURCE_DESC`, console flavour. The layout field is the one that carries the answer.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct ResourceDesc {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array: u16,
    pub mips: u16,
    pub format: u32,
    pub samples: u32,
    pub quality: u32,
    /// On the console this is `0x100 | mode`; see the module comment.
    pub layout: u32,
    pub flags: u32,
}

const _: () = assert!(std::mem::size_of::<ResourceDesc>() == 0x38);

// The offsets are what the title reads and writes. Pinned by hand, in the same style as
// `xmem`'s working set, because a reordered field here reads as a texture of the wrong size.
const _: () = assert!(std::mem::offset_of!(ResourceDesc, dimension) == 0x00);
const _: () = assert!(std::mem::offset_of!(ResourceDesc, alignment) == 0x08);
const _: () = assert!(std::mem::offset_of!(ResourceDesc, width) == 0x10);
const _: () = assert!(std::mem::offset_of!(ResourceDesc, height) == 0x18);
const _: () = assert!(std::mem::offset_of!(ResourceDesc, depth_or_array) == 0x1c);
const _: () = assert!(std::mem::offset_of!(ResourceDesc, mips) == 0x1e);
const _: () = assert!(std::mem::offset_of!(ResourceDesc, format) == 0x20);
const _: () = assert!(std::mem::offset_of!(ResourceDesc, samples) == 0x24);
const _: () = assert!(std::mem::offset_of!(ResourceDesc, quality) == 0x28);
const _: () = assert!(std::mem::offset_of!(ResourceDesc, layout) == 0x2c);
const _: () = assert!(std::mem::offset_of!(ResourceDesc, flags) == 0x30);

/// The bit that says "a swizzle mode follows", as one working implementation spells it.
const SWIZZLED: u32 = 0x100;
/// The console library's mode numbers.
///
/// **Linear is 1, and zero is not linear.** This was assumed the other way round — `MODE_LINEAR = 0`, so
/// `XGSuggestSwizzleMode` answered `0x100` for a streamed texture and believed it had said linear. The
/// layout field is decoded elsewhere as: bare `0` means "no mode given, infer one from the flags" (a plain
/// texture becoming a 4 KB swizzle, a depth buffer a 64 KB Z, a render target a 64 KB R); bare `1` means
/// linear; and `0x100 | n` carries swizzle `n` explicitly, the low byte passed straight through. Both
/// readings therefore agree that the *number* for linear is 1, and that `0x100` asks for swizzle zero — a
/// tiled layout, with the title writing a texture in tiles while our imported image reads it as rows.
///
/// Every streamed texture would have sampled as scrambled pixels, which is the kind of failure that eats
/// a launch test and then several days: the pixels are wrong, the pipeline is fine, and nothing errors.
const MODE_LINEAR: u32 = 1;
/// The 64 KiB mode that implementation picks for depth, and the render-target mode respectively.
const MODE_DEPTH: u32 = 6;
const MODE_RENDER: u32 = 4;

const TEXTURE_1D: u32 = 2;
const ALLOW_RENDER_TARGET: u32 = 1;
const ALLOW_DEPTH_STENCIL: u32 = 2;

/// Whether to hand the title the console's layout or ours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Streamed assets linear, so they can be sampled out of host memory with no upload.
    HostSampled,
    /// What the console library would have said, for comparison runs.
    ConsoleLike,
}

static POLICY_CONSOLE: AtomicBool = AtomicBool::new(false);

/// Read the policy once, from `XG_SWIZZLE=console`.
///
/// A switch rather than a compile-time choice because the question — does the title honour a linear
/// answer for its streamed textures? — can only be settled by running it, and settling it must not
/// need a rebuild.
pub fn policy() -> Policy {
    if POLICY_CONSOLE.load(Ordering::Relaxed) {
        return Policy::ConsoleLike;
    }
    static READ: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    READ.get_or_init(|| {
        if let Ok(v) = std::env::var("XG_SWIZZLE") {
            POLICY_CONSOLE.store(v.trim().eq_ignore_ascii_case("console"), Ordering::Relaxed);
        }
    });
    if POLICY_CONSOLE.load(Ordering::Relaxed) {
        Policy::ConsoleLike
    } else {
        Policy::HostSampled
    }
}

/// The mode number a texture should get, before the `0x100` bit that says a mode is present.
pub fn mode_for(desc: &ResourceDesc, policy: Policy) -> u32 {
    // A 1D texture is linear in both policies, so the branch order below only matters for 2D and up.
    if desc.dimension == TEXTURE_1D {
        return MODE_LINEAR;
    }
    let target = desc.flags & ALLOW_RENDER_TARGET != 0;
    let depth = desc.flags & ALLOW_DEPTH_STENCIL != 0;
    match policy {
        // The card writes these; they live in card memory and the console's modes are right for them.
        _ if target || depth || policy == Policy::ConsoleLike => {
            if depth {
                MODE_DEPTH
            } else if target {
                MODE_RENDER
            } else {
                // The console library's default for a plain texture.
                3
            }
        }
        // The streamed case: written by the CPU into host memory, sampled from there.
        _ => MODE_LINEAR,
    }
}

/// Whether a resource's bytes are rows, which is the single question the pool lives or dies on, asked
/// per resource rather than in the abstract.
///
/// The point of naming this separately from [`mode_for`] is that `mode_for` answers a question the title
/// asks, while this answers the question we cannot ask: given what the title actually creates, how much
/// of its texture set can be sampled where it lies. That is not knowable from a header — it is a property
/// of this title's content, and the first ordinary launch measures it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sampleability {
    /// Rows, one after another. An imported host image *is* this, so it samples with no copy at all.
    InPlace,
    /// A console swizzle: the bytes are not rows, and sampling them in place reads scrambled pixels.
    /// The number is the mode byte when one was given, and 0 when the layout was left to be inferred.
    Swizzled(u32),
    /// More than one sample per pixel. Whether that can sit in host memory at all is its own experiment;
    /// nothing here claims it can.
    Multisampled,
    /// Not a texture shape we read. A buffer reaches here, and so does any dimension we have not seen.
    NotATexture,
}

/// The dimensions we have seen spelled: 2 is 1D and 3 is 2D. Console numbering is its own — it is one
/// past PC's for the cases we know — so anything else is reported by number and treated as not a texture
/// rather than guessed at. A 3D texture is the likely case here, and being conservative costs a log line,
/// not correctness.
const DIM_1D: u32 = 2;
const DIM_2D: u32 = 3;

/// What the layout field means for a resource the title is making, as opposed to what we would answer for
/// one it asks us about. Bare `0` is not linear: it is "no mode given", and the title's own flags then
/// pick a swizzle — a depth buffer's 64 KB Z, a render target's 64 KB R, everything else a 4 KB swizzle.
pub fn sampleability(desc: &ResourceDesc) -> Sampleability {
    if desc.dimension != DIM_1D && desc.dimension != DIM_2D {
        return Sampleability::NotATexture;
    }
    if desc.samples > 1 {
        return Sampleability::Multisampled;
    }
    match desc.layout {
        1 => Sampleability::InPlace,
        0 => Sampleability::Swizzled(0),
        l if l & !0xff == SWIZZLED => {
            if l & 0xff == MODE_LINEAR {
                Sampleability::InPlace
            } else {
                Sampleability::Swizzled(l & 0xff)
            }
        }
        // An encoding we do not read is treated as not-rows. The design degrades to a copy, which is the
        // state of every other layer, rather than to wrong pixels, which is nobody's.
        _ => Sampleability::Swizzled(desc.layout & 0xff),
    }
}

/// Running counts, so one line of the ordinary log carries the ratio the whole design is judged on.
static COUNTS: [std::sync::atomic::AtomicU64; 4] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

fn bump(which: usize) -> u64 {
    COUNTS[which].fetch_add(1, Ordering::Relaxed) + 1
}

/// The four counts, in the order the enum lists them.
pub fn tally() -> [u64; 4] {
    let mut out = [0u64; 4];
    for (slot, cell) in out.iter_mut().zip(COUNTS.iter()) {
        *slot = cell.load(Ordering::Relaxed);
    }
    out
}

/// The name a log line uses for a verdict, with the mode number when there is one.
pub fn name(v: Sampleability) -> String {
    match v {
        Sampleability::InPlace => "in place".to_string(),
        Sampleability::Swizzled(0) => "swizzled (inferred from flags)".to_string(),
        Sampleability::Swizzled(m) => format!("swizzled (mode {m})"),
        Sampleability::Multisampled => "multisampled".to_string(),
        Sampleability::NotATexture => "not a texture".to_string(),
    }
}

/// Said once per distinct answer, so the ordinary log tells us whether the title took it.
static SAID: std::sync::OnceLock<std::sync::Mutex<Vec<u32>>> = std::sync::OnceLock::new();

fn report_once(desc: &ResourceDesc, mode: u32) {
    // Counted every time, printed only when the shape is new: the ratio is the measurement and the title
    // may create ten thousand textures of one shape, which the log should summarise rather than recite.
    let seen = bump(match sampleability(desc) {
        Sampleability::InPlace => 0,
        Sampleability::Swizzled(_) => 1,
        Sampleability::Multisampled => 2,
        Sampleability::NotATexture => 3,
    });

    let key = (desc.dimension << 24) | (desc.flags << 8) | mode;
    let said = SAID.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    let mut log = said.lock().unwrap_or_else(|p| p.into_inner());
    let fresh = !log.contains(&key);
    if fresh {
        log.push(key);
    }
    if !fresh && !seen.is_multiple_of(4096) {
        return;
    }
    let t = tally();
    println!(
        "xg: {}x{} mips {} fmt {:#x} dims {} samples {} layout {:#x} flags {:#x} -> {} | {} in place, {} swizzled, {} msaa, {} other",
        desc.width,
        desc.height,
        desc.mips,
        desc.format,
        desc.dimension,
        desc.samples,
        desc.layout,
        desc.flags,
        name(sampleability(desc)),
        t[0],
        t[1],
        t[2],
        t[3]
    );
}

/// `XGSuggestSwizzleMode(desc, flags, out)` — the title asks, and puts the answer in its own
/// description. Nulls are refused rather than guessed at.
///
/// # Safety
///
/// `desc` and `out` must be the title's own description and its own dword, or null. The Windows
/// contract, unchanged: a non-null pointer that names nothing is the caller's bug to take.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "win64" fn XGSuggestSwizzleMode(desc: *const ResourceDesc, flags: u32, out: *mut u32) -> HResult {
    let _ = flags;
    if desc.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: both checked non-null above; they are the title's own description and its own dword.
    let d = unsafe { *desc };
    let mode = mode_for(&d, policy());
    // SAFETY: `out` checked non-null.
    unsafe { *out = SWIZZLED | mode };
    report_once(&d, mode);
    S_OK
}

/// `XGCreateTextureComputer(desc, flags, riid, out)` — refused, on purpose, see the module comment.
///
/// A computer is asked for mip offsets, slice offsets, subresource sizes, and the copy between a
/// linear buffer and tiled memory, for every compressed format this title streams. A guess at any of
/// it does not fail loudly; it draws scrambled geometry minutes later. The refusal is the honest
/// answer until the layout library behind it is built.
///
/// # Safety
///
/// `out` must be writable room for one pointer, or null.
#[cfg_attr(feature = "dll", unsafe(no_mangle))]
pub unsafe extern "win64" fn XGCreateTextureComputer(
    desc: *const ResourceDesc,
    flags: u32,
    riid: *const u8,
    out: *mut *mut core::ffi::c_void,
) -> HResult {
    let _ = (desc, flags, riid);
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; writing the failure code needs no other guarantee.
    unsafe { *out = std::ptr::null_mut() };
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        println!("xg: XGCreateTextureComputer refused — the texture layout library is not built yet");
    }
    E_NOTIMPL
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(dimension: u32, flags: u32) -> ResourceDesc {
        ResourceDesc {
            dimension,
            width: 1024,
            height: 1024,
            mips: 1,
            format: 70,
            flags,
            ..Default::default()
        }
    }

    #[test]
    fn a_streamed_texture_is_answered_linear() {
        // The row that deletes the upload copy.
        assert_eq!(mode_for(&desc(3, 0), Policy::HostSampled), MODE_LINEAR);
    }

    #[test]
    fn a_render_target_keeps_the_cards_mode() {
        // Pushing a target into host memory fights the driver; the card owns these.
        assert_eq!(
            mode_for(&desc(3, ALLOW_RENDER_TARGET), Policy::HostSampled),
            MODE_RENDER
        );
        assert_eq!(
            mode_for(&desc(3, ALLOW_DEPTH_STENCIL), Policy::HostSampled),
            MODE_DEPTH
        );
    }

    #[test]
    fn one_dimension_is_linear_in_both_policies() {
        assert_eq!(mode_for(&desc(TEXTURE_1D, 0), Policy::HostSampled), MODE_LINEAR);
        assert_eq!(mode_for(&desc(TEXTURE_1D, 0), Policy::ConsoleLike), MODE_LINEAR);
    }

    #[test]
    fn the_console_policy_never_answers_linear_for_2d() {
        let m = mode_for(&desc(3, 0), Policy::ConsoleLike);
        assert_ne!(m, MODE_LINEAR, "comparison runs must look like the console library");
    }

    #[test]
    fn the_layout_word_says_a_mode_is_present() {
        let d = desc(3, 0);
        let mut out = 0xffff_ffffu32;
        // SAFETY: both are ours.
        let hr = unsafe { XGSuggestSwizzleMode(&d, 0, &mut out) };
        assert_eq!(hr, S_OK);
        assert_ne!(out & SWIZZLED, 0, "the bit that says a mode follows");
        assert_eq!(out & !SWIZZLED, mode_for(&d, policy()));
    }

    #[test]
    fn a_null_description_or_a_null_answer_is_refused_without_writing() {
        let mut out = 0xdead_beefu32;
        // SAFETY: null in, which is the case under test.
        assert_eq!(unsafe { XGSuggestSwizzleMode(std::ptr::null(), 0, &mut out) }, E_INVALIDARG);
        assert_eq!(out, 0xdead_beef, "and the caller's memory is untouched");
        // SAFETY: as above.
        assert_eq!(
            unsafe { XGSuggestSwizzleMode(&desc(3, 0), 0, std::ptr::null_mut()) },
            E_INVALIDARG
        );
    }

    #[test]
    fn the_computer_is_refused_rather_than_invented() {
        let mut p: *mut core::ffi::c_void = std::ptr::without_provenance_mut(0x1);
        let d = desc(3, 0);
        let iid = [0u8; 16];
        // SAFETY: our own memory; the null interface id is a stand-in for a real one.
        let hr = unsafe { XGCreateTextureComputer(&d, 0, iid.as_ptr(), &mut p) };
        assert_eq!(hr, E_NOTIMPL);
        assert!(p.is_null(), "a refusal must not leave a plausible pointer behind");
    }
    #[test]
    fn a_layout_of_one_is_in_place_and_a_bare_zero_is_not() {
        // The whole design rests on this distinction, and the bug that came from missing it was that bare
        // zero looked like "linear" to us.
        let mut d = desc(3, 0);
        d.layout = 1;
        assert_eq!(sampleability(&d), Sampleability::InPlace);
        d.layout = 0x101;
        assert_eq!(sampleability(&d), Sampleability::InPlace, "0x100 | 1 says linear explicitly");
        d.layout = 0;
        assert_eq!(
            sampleability(&d),
            Sampleability::Swizzled(0),
            "bare 0 means the title infers a swizzle from its own flags"
        );
        d.layout = 0x104;
        assert_eq!(sampleability(&d), Sampleability::Swizzled(4));
        d.layout = 0x200;
        assert_eq!(
            sampleability(&d),
            Sampleability::Swizzled(0),
            "an encoding we do not read is treated as not-rows: a copy, never wrong pixels"
        );
    }

    #[test]
    fn shapes_that_are_not_plain_2d_textures_are_named_as_such() {
        let mut d = desc(3, 0);
        d.layout = 1;
        d.samples = 4;
        assert_eq!(sampleability(&d), Sampleability::Multisampled, "rows at 4x is not rows");
        d.samples = 1;
        d.dimension = 0;
        assert_eq!(sampleability(&d), Sampleability::NotATexture);
        d.dimension = 9;
        assert_eq!(sampleability(&d), Sampleability::NotATexture, "an unseen dimension is not guessed at");
        d.dimension = DIM_2D;
        assert_eq!(sampleability(&d), Sampleability::InPlace, "and 3 is 2D, so it is back to rows");
    }

    #[test]
    fn every_resource_is_counted_even_when_the_log_line_is_new_only_once() {
        let before = tally();
        let mut d = desc(3, 0);
        d.layout = 1;
        // SAFETY: a description and a dword of ours.
        unsafe { XGSuggestSwizzleMode(&d, 0, &mut 0u32) };
        let after = tally();
        // Strictly greater, not `before + 1`. The tally is one counter for the process and cargo runs tests
        // in threads, so another test's call can land between the two reads — which is exactly how this
        // assertion failed one morning after passing for weeks. A test that asserts an exact delta on shared
        // state is asserting a schedule, and the schedule is not what this is about: what matters is that a
        // resource is counted even when its shape is already in the log, and that counting one kind does not
        // disturb the others.
        assert!(after[0] > before[0], "the in-place count moved");
        assert_eq!(after[1], before[1], "the swizzled count is untouched by an in-place resource");
        assert_eq!(after[2], before[2], "and so is the multisample count");
        assert_eq!(after[3], before[3], "and the catch-all");
    }

    #[test]
    fn a_streamed_texture_is_answered_with_the_linear_mode_and_not_with_swizzle_zero() {
        // The value on the wire, not the constant: MODE_LINEAR was 0, so the exported call answered
        // 0x100 — swizzle zero, a tiled layout — while the log cheerfully reported "linear", and every
        // streamed texture would have been written in tiles and read as rows.
        let mut d = desc(3, 0);
        d.width = 512;
        d.height = 512;
        let mut out = 0xFFFF_FFFFu32;
        // SAFETY: both are ours and non-null.
        let hr = unsafe { XGSuggestSwizzleMode(&d, 0, &mut out) };
        assert_eq!(hr, S_OK);
        assert_eq!(out & 0xFF, 1, "the mode byte for linear is 1");
        assert_eq!(out, 0x101, "0x100 is swizzle zero: tiled, and scrambled pixels");
        assert_eq!(out & 0x100, 0x100, "and the bit that says a mode was actually given");
    }

}
