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

/// `D3D12_RESOURCE_DESC1`, the console flavour: the description above with the sampler-feedback mip region the
/// newer struct adds.
///
/// The fields are written out flat rather than nesting [`ResourceDesc`], and that is a layout fact rather than a
/// style choice. `ResourceDesc` is 0x38 bytes because it pads out after `flags` at 0x30; inside `DESC1` a `u32`
/// follows `flags` immediately, so the mip region sits at **0x34** and the whole struct is 0x40. Nesting would
/// have pushed it to 0x38 and 0x48, and every field after `flags` would have been read from the wrong address —
/// which is invisible until a texture is the wrong size. The reference layer's own `ResourceDesc1` agrees:
/// `flags` at 48, `mip_region` at 52, size 64.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct ResourceDesc1 {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array: u16,
    pub mips: u16,
    pub format: u32,
    pub samples: u32,
    pub quality: u32,
    /// On the console this is `0x100 | mode`, as in [`ResourceDesc`].
    pub layout: u32,
    pub flags: u32,
    /// `SamplerFeedbackMipRegion`: three dimensions, zero unless the title uses sampler feedback. It changes no
    /// footprint, which is why slot 108 shares slot 25's arithmetic.
    pub mip_region: [u32; 3],
}

const _: () = assert!(std::mem::size_of::<ResourceDesc1>() == 0x40);
const _: () = assert!(std::mem::offset_of!(ResourceDesc1, flags) == 0x30);
const _: () = assert!(std::mem::offset_of!(ResourceDesc1, mip_region) == 0x34);

impl ResourceDesc1 {
    /// The plain description this starts with: the same fields, in the same order, up to `flags`.
    pub fn plain(&self) -> ResourceDesc {
        ResourceDesc {
            dimension: self.dimension,
            alignment: self.alignment,
            width: self.width,
            height: self.height,
            depth_or_array: self.depth_or_array,
            mips: self.mips,
            format: self.format,
            samples: self.samples,
            quality: self.quality,
            layout: self.layout,
            flags: self.flags,
        }
    }
}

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

/// How much room one `LINEAR` level takes, and where its rows begin.
///
/// This is what `GetResourceAllocationInfo` has to answer with, and the numbers come from the driver rather
/// than from a rule remembered about console layouts: `spike/linear-footprint.c` asked for ten formats across
/// six shapes and every answer matched the two lines below. Getting this wrong is not a wrong number in a
/// log — it is the last row of a texture landing inside the next resource.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Footprint {
    /// Bytes of the level, from its first row to the end of its last one.
    pub size: usize,
    /// Stride between rows. The CPU walks imported memory by this number, so it is reported and not assumed.
    pub pitch: usize,
}

/// What a `LINEAR` row is padded to, and what the driver wants a level's start aligned to. Measured: every
/// format from one byte to sixteen, and every block format, reported `alignment 32`, and a width of 129
/// texels of `rgba8` came back with a pitch of 544 — 516 rounded up to the next 32.
///
/// It is a *minimum* row size as well as a rounding: a 1x1 image of anything, `r8` or BC3, costs 32 bytes.
/// That is what makes the tail of a mip chain cost 32 bytes per level instead of 1, and a chain of twelve
/// levels carries a few hundred bytes of tail that a `width x height x bpp` estimate would not predict.
pub const LINEAR_ALIGN: usize = 32;

/// The most mip levels a `LINEAR` image may have on this driver.
///
/// Not a tuning knob: `mipLevels = 2` is `VK_ERROR_FORMAT_NOT_SUPPORTED` for every format tried, with the
/// initial layout `GENERAL`, `UNDEFINED` and `SHADER_READ_ONLY_OPTIMAL` alike, so it is the mip count and
/// not the state we asked for. A tiled (`OPTIMAL`) chain of seven levels is accepted in the same call, which
/// is the control that makes the finding mean something. The consequence is in [`linear_chain`]: a mip chain
/// is several images at successive offsets, not one image with several levels.
pub const MAX_LINEAR_MIPS: u32 = 1;

/// The footprint of one `LINEAR` level of `width` by `height`, for a format whose unit is a
/// `block_w` x `block_h` block of `block_bytes` bytes — which covers both a texel-sized format (`1, 1, n`)
/// and a block-compressed one (`4, 4, 8` for BC1, `4, 4, 16` for BC3 and friends).
///
/// Two lines, and both of them are the measured rule: rows count *blocks*, not texels, and the row is then
/// padded to [`LINEAR_ALIGN`]. Skipping the block step is a 16x error on the pitch of every BC texture, and
/// skipping the pad is a smaller error that only shows up on widths nobody tests at — 127 and 129 are in the
/// spike for exactly that reason.
///
/// Arithmetic saturates rather than wrapping: a level too large for the address space ends up at
/// `usize::MAX`, which the pool's bounds check refuses, instead of becoming a small size that fits anywhere.
pub fn linear_footprint(
    block_bytes: u32,
    block_w: u32,
    block_h: u32,
    width: u32,
    height: u32,
) -> Footprint {
    let blocks_across = (width as usize).saturating_add(block_w as usize - 1) / block_w as usize;
    let rows = (height as usize).saturating_add(block_h as usize - 1) / block_h as usize;
    let unpadded = blocks_across.saturating_mul(block_bytes as usize);
    let pitch = unpadded.next_multiple_of(LINEAR_ALIGN);
    Footprint { size: pitch.saturating_mul(rows), pitch }
}

/// One `LINEAR` image per mip level, at successive offsets, which is how a chain is laid out given
/// [`MAX_LINEAR_MIPS`]. The offsets are what the layer binds its per-level images at; the total is what
/// `GetResourceAllocationInfo` answers with, so the title and we agree on the size of the thing without
/// either of us having to know the driver's tiled geometry.
///
/// The driver's own answer for a seven-level `OPTIMAL` chain of the same texture is larger than this sum —
/// 23552 against 21504 for a 64x64 `rgba8` — and that difference is deliberate: we are describing memory the
/// CPU can walk, and paying for a tiling we cannot read would be paying twice.
pub fn linear_chain(
    block_bytes: u32,
    block_w: u32,
    block_h: u32,
    width: u32,
    height: u32,
    mips: u32,
) -> Vec<(usize, Footprint)> {
    let mut out = Vec::with_capacity(mips as usize);
    let mut at = 0usize;
    for level in 0..mips {
        let w = (width >> level).max(1);
        let h = (height >> level).max(1);
        let fp = linear_footprint(block_bytes, block_w, block_h, w, h);
        out.push((at, fp));
        // Checked, and saturated on overflow: `next_multiple_of` panics on a value already at the top of the
        // address space, which is exactly where a saturated level leaves it. A chain whose total is
        // `usize::MAX` is a chain the pool's bounds check refuses, and it has to get there by arithmetic
        // rather than by taking the process down with it.
        at = at
            .saturating_add(fp.size)
            .checked_next_multiple_of(LINEAR_ALIGN)
            .unwrap_or(usize::MAX);
    }
    out
}

/// The bytes a whole chain occupies, which is the number to hand back for a resource.
pub fn linear_chain_size(
    block_bytes: u32,
    block_w: u32,
    block_h: u32,
    width: u32,
    height: u32,
    mips: u32,
) -> usize {
    let chain = linear_chain(block_bytes, block_w, block_h, width, height, mips);
    let Some((at, fp)) = chain.last() else {
        return 0;
    };
    at.saturating_add(fp.size)
}

/// What a format's storage unit is: how many bytes, and how many texels on a side they cover.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FormatInfo {
    /// Bytes per block.
    pub bytes: u32,
    /// Texels per block edge: 1 for an ordinary format, 4 for block-compressed ones.
    pub block: u32,
}

/// The format's storage unit, by its number.
///
/// **The number is a `DXGI_FORMAT`.** `docs/knowledge.md` said otherwise for a while, on the strength of
/// noticing that this field puts `R8_TYPELESS` at 60 and `R8_UNORM` at 61 — which is exactly where
/// `DXGI_FORMAT` puts them (`/usr/lib/mingw64-toolchain/x86_64-w64-mingw32/include/dxgiformat.h`:
/// `DXGI_FORMAT_R8_TYPELESS = 0x3c`). The observation was right and the conclusion drawn from it was wrong,
/// and the cost of that error was a blocked path: with the field treated as a private numbering the format
/// table had to be reverse-engineered, when the authoritative table is a header on this machine. The ranges
/// below are the reference's — the implementation that runs this title today, which agrees — and the spot
/// checks in the tests are quoted from the header, so a transcription error shows up as a failing test
/// rather than as memory corruption.
///
/// Formats with no size (0, and the video and packed ranges the reference does not answer either) return
/// `None`, which the caller turns into a refusal rather than a guess.
pub fn format_info(format: u32) -> Option<FormatInfo> {
    let (bytes, block) = match format {
        1..=4 => (16, 1),
        5..=8 => (12, 1),
        9..=22 => (8, 1),
        23..=47 | 67 | 87..=93 | 116 | 117 | 189 | 191 => (4, 1),
        48..=59 | 68 | 69 | 85 | 86 | 115 => (2, 1),
        60..=65 | 190 => (1, 1),
        70..=72 | 79..=81 => (8, 4),
        73..=78 | 82..=84 | 94..=99 => (16, 4),
        118..=120 => (3, 1),
        _ => return None,
    };
    Some(FormatInfo { bytes, block })
}

/// The depth-stencil formats, which are not answerable as a linear footprint yet.
///
/// They are `DXGI_FORMAT_R32G8X24_TYPELESS` through `X32_TYPELESS_G8X24_UINT` (19 to 22) and
/// `R24G8_TYPELESS` through `X24_TYPELESS_G8_UINT` (44 to 47) — read off the header, not recalled. Two
/// reasons to refuse rather than compute: a depth image is not sampled the way the measured rule was
/// measured, and the two-plane forms (a depth plane and a stencil plane with different formats and, in the
/// reference, a 512-byte row alignment of their own) need a layout we have not asked the driver about. A
/// depth buffer is a render target and stays on the card anyway.
fn depth_stencil(format: u32) -> bool {
    matches!(format, 19..=22 | 44..=47)
}

/// The alignment every resource must start on, which is what `GetResourceAllocationInfo` answers with and
/// therefore what the title believes it may rely on.
///
/// This is the console's number, not PC D3D12's (the PC default is the same 64 KiB for textures but is
/// reached differently and is not what this title was built against), and it is stated **once, here**, because
/// two separate components have to agree on it and the disagreement is silent:
///
/// - the device answers slot 25 with it, so the title rounds every resource's size up to it and puts the next
///   resource at the next multiple of it;
/// - the pool must place on it, or **the title's own arithmetic overflows the granule we handed out** — a
///   resource promised 64 KiB that we placed in a 4 KiB granule will be written past its end into whatever the
///   pool placed next, which is a corrupted texture with no error anywhere.
///
/// A pool may place on a *coarser* granule and remain correct, because the title only ever starts a resource
/// on a multiple of this. It may not place on a finer one.
pub const DEFAULT_RESOURCE_ALIGNMENT: u64 = 64 << 10;

/// How much room this resource takes when we answer it with a linear layout, and `None` when we cannot say.
///
/// This is the answer `GetResourceAllocationInfo` gives. It is the measured `LINEAR` rule applied through
/// the format's own unit, so the number is one the driver itself returned for that shape — and it is
/// deliberately *our* layout rather than the console's tiled one, which the reference computes with a
/// 256-byte pitch and a swizzle table we would then have to be able to read from the CPU.
///
/// `None` for a resource that is not a texture, for multisampled ones, for 3D (the footprint probe asked
/// about 2D; extrapolating a rule to a third dimension is how a size ends up too small) and for
/// depth-stencil. An array or cube repeats the chain per slice, which is what "memory the CPU walks" means
/// for one and what the per-level image bindings will follow.
pub fn linear_allocation(desc: &ResourceDesc) -> Option<usize> {
    if !matches!(desc.dimension, DIM_1D | DIM_2D) || desc.samples > 1 || depth_stencil(desc.format) {
        return None;
    }
    let info = format_info(desc.format)?;
    // `width` is 64 bits on the description and 32 in the arithmetic, because a row of texels that needs
    // more than four gigapixels is not a texture anyone is going to place in a 7.7 GiB pool. Refusing it
    // here says so; truncating it would size the resource at a fraction of itself.
    let width = u32::try_from(desc.width).ok()?;
    let mips = u32::from(desc.mips.max(1));
    let chain = linear_chain(info.bytes, info.block, info.block, width, desc.height.max(1), mips);
    let (at, last) = chain.last()?;
    let slices = usize::from(desc.depth_or_array.max(1));
    Some((at + last.size).saturating_mul(slices))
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

    // Every number below is `spike/linear-footprint.c`'s answer on this driver, quoted rather than
    // recomputed: the point is that the rule in this file and the driver agree, and a rule tested against
    // itself proves nothing.
    #[test]
    fn a_linear_row_is_padded_to_thirty_two_bytes() {
        // 127 texels of r8: 127 bytes, padded to 128, times 127 rows.
        assert_eq!(linear_footprint(1, 1, 1, 127, 127), Footprint { size: 16256, pitch: 128 });
        // 129 texels of rgba8 measured pitch 544 — 516 rounded up — and 544 * 65 for the size.
        assert_eq!(linear_footprint(4, 1, 1, 129, 65), Footprint { size: 35360, pitch: 544 });
        // A power-of-two width needs no padding, so the pitch is the width: the case that hides a missing
        // pad, and the reason the two rows above exist.
        assert_eq!(linear_footprint(4, 1, 1, 256, 256), Footprint { size: 262144, pitch: 1024 });
        assert_eq!(linear_footprint(4, 1, 1, 1920, 1080), Footprint { size: 8294400, pitch: 7680 });
    }

    #[test]
    fn a_block_compressed_row_counts_blocks_and_not_texels() {
        // BC1 at 127x127: 32 blocks across at 8 bytes is 256 either way, so the pitch alone does not
        // distinguish the rules; the size does, because the rows are blocks too.
        assert_eq!(linear_footprint(8, 4, 4, 127, 127), Footprint { size: 8192, pitch: 256 });
        // 129 across is 33 blocks = 264 bytes, padded to 288, and 17 block rows: the row that a
        // texel-arithmetic rule gets wrong by sixteen times.
        assert_eq!(linear_footprint(8, 4, 4, 129, 65), Footprint { size: 4896, pitch: 288 });
        assert_eq!(linear_footprint(16, 4, 4, 129, 65), Footprint { size: 9248, pitch: 544 });
        // The smallest BC texture is one whole block — and that block still pays a full padded row, because
        // the 32-byte minimum is measured, not inferred: 1x1 and 4x4 came back `size 32` for BC1 and BC3
        // alike. The first version of this line asserted 16 from what a block *is*, which is how an
        // unmeasured case in a test turns into a wrong rule that looks verified.
        assert_eq!(linear_footprint(16, 4, 4, 1, 1), Footprint { size: 32, pitch: 32 });
        assert_eq!(linear_footprint(8, 4, 4, 4, 4), Footprint { size: 32, pitch: 32 });
        // Four blocks across at sixteen bytes is 64, already aligned, over four block rows.
        assert_eq!(linear_footprint(16, 4, 4, 16, 16), Footprint { size: 256, pitch: 64 });
    }

    #[test]
    fn a_chain_is_one_level_after_another_and_ends_on_its_own_size() {
        let chain = linear_chain(4, 1, 1, 64, 64, 3);
        assert_eq!(
            chain,
            vec![
                (0, Footprint { size: 16384, pitch: 256 }),
                (16384, Footprint { size: 4096, pitch: 128 }),
                (20480, Footprint { size: 1024, pitch: 64 }),
            ]
        );
        assert_eq!(linear_chain_size(4, 1, 1, 64, 64, 3), 21504);
        // A chain of one is the level itself, and a chain of none is no memory at all rather than a panic.
        assert_eq!(linear_chain_size(4, 1, 1, 64, 64, 1), 16384);
        assert_eq!(linear_chain_size(4, 1, 1, 64, 64, 0), 0);
    }

    #[test]
    fn an_absurd_size_saturates_instead_of_becoming_small() {
        // The failure this guards is the quiet one: a width and height whose product wraps would look like a
        // small texture, and the pool would happily place it.
        let fp = linear_footprint(16, 1, 1, u32::MAX, u32::MAX);
        assert_eq!(fp.size, usize::MAX);
        assert_eq!(linear_chain_size(16, 1, 1, u32::MAX, u32::MAX, 4), usize::MAX);
    }

#[cfg(test)]
mod tests {
    // The numbers in these names are `DXGI_FORMAT` values quoted from
    // /usr/lib/mingw64-toolchain/x86_64-w64-mingw32/include/dxgiformat.h, which is what makes them
    // evidence rather than a guess about a header.
    #[test]
    fn a_format_number_is_a_dxgi_format_and_its_unit_is_measured_from_there() {
        assert_eq!(format_info(60), Some(FormatInfo { bytes: 1, block: 1 }), "R8_TYPELESS = 0x3c");
        assert_eq!(format_info(61), Some(FormatInfo { bytes: 1, block: 1 }), "R8_UNORM = 0x3d");
        assert_eq!(format_info(28), Some(FormatInfo { bytes: 4, block: 1 }), "R8G8B8A8_UNORM = 0x1c");
        assert_eq!(format_info(26), Some(FormatInfo { bytes: 4, block: 1 }), "R11G11B10_FLOAT = 0x1a");
        assert_eq!(format_info(10), Some(FormatInfo { bytes: 8, block: 1 }), "R16G16B16A16_FLOAT = 0xa");
        assert_eq!(format_info(71), Some(FormatInfo { bytes: 8, block: 4 }), "BC1_UNORM = 0x47");
        assert_eq!(format_info(83), Some(FormatInfo { bytes: 16, block: 4 }), "BC5_UNORM = 0x53");
        assert_eq!(format_info(99), Some(FormatInfo { bytes: 16, block: 4 }), "BC7_UNORM_SRGB = 0x63");
        assert_eq!(format_info(0), None, "UNKNOWN has no size, and guessing one is worse than refusing");
        assert_eq!(format_info(200), None);
    }

    #[test]
    fn a_linear_allocation_is_the_measured_footprint_through_the_format_unit() {
        // Both expected sizes are `spike/linear-footprint.c` answers: rgba8 at 256x256, and BC3 at 129x65
        // where the block arithmetic and the 32-byte pad both have to be right.
        let mut d = desc(3, 0);
        d.format = 28;
        d.width = 256;
        d.height = 256;
        d.mips = 1;
        assert_eq!(linear_allocation(&d), Some(262144));
        d.format = 77; // BC3_UNORM_SRGB, 16 bytes over a 4x4 block
        d.width = 129;
        d.height = 65;
        assert_eq!(linear_allocation(&d), Some(9248));
        // A chain is the levels one after another, and a cube repeats that chain six times.
        d.format = 28;
        d.width = 64;
        d.height = 64;
        d.mips = 3;
        assert_eq!(linear_allocation(&d), Some(21504));
        d.depth_or_array = 6;
        assert_eq!(linear_allocation(&d), Some(6 * 21504));
    }

    #[test]
    fn what_a_linear_allocation_refuses_to_size() {
        // Depth-stencil: 19..=22 and 44..=47 are the D32_S8 and D24 families in the header, and neither the
        // two-plane layout nor a linear depth image was ever measured.
        let mut d = desc(3, 0);
        d.format = 45; // D24_UNORM_S8_UINT = 0x2d
        d.width = 256;
        d.height = 256;
        d.mips = 1;
        assert_eq!(linear_allocation(&d), None);
        // Multisampled, and a dimension the footprint probe never asked about.
        let mut ms = desc(3, 0);
        ms.format = 28;
        ms.samples = 4;
        assert_eq!(linear_allocation(&ms), None, "MSAA has no linear form");
        let mut three_d = desc(3, 0);
        three_d.format = 28;
        three_d.dimension = 4;
        assert_eq!(linear_allocation(&three_d), None, "3D is not a measured shape");
        let mut buf = desc(1, 0);
        buf.format = 28;
        assert_eq!(linear_allocation(&buf), None, "a buffer is sized by its own length");
    }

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
