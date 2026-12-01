//! Root signatures: the layout the title described, kept in a container of our own making.
//!
//! # Why the format is ours
//!
//! A root signature reaches this layer as an opaque blob: the title calls `D3D12SerializeVersionedRootSignature`
//! to turn its description into bytes and hands those bytes to `ID3D12Device::CreateRootSignature`. **We export
//! the serializer** — it is one of the three graphics entry points the title imports, alongside
//! `D3D12XboxCreateDevice` and `D3D12ConfigureVirtualMemoryX`. So the bytes are written by us and read by us,
//! and the format between the two is our decision.
//!
//! That matters because Microsoft's serialized layout is **not in any header**: it is what
//! `D3D12SerializeRootSignature` happens to emit. It is the reason a working implementation of this title
//! delegates serialization to the host's real `d3d12.dll` — it never parses the blob at all, it stores the
//! bytes and lets the host interpret them when a pipeline is built. We have no host `d3d12.dll`. There is no
//! version of this where we get to be opaque.
//!
//! Two checks said there is nothing baked to be compatible with: the executable and
//! `amd_fidelityfx_upscaler_xbox.dll` — the one image that imports a root-signature *deserializer* — contain
//! no `RSG1` or `RSG2` fourcc, the tags Microsoft's serializer writes. So no shipped blob is waiting for us.
//! The tag check in [`parse`] is what makes that a safe assumption rather than a hopeful one: a blob that is
//! not ours is refused with its first four bytes printed, instead of being parsed as if it were and turning
//! into a pipeline layout assembled from somebody else's numbers.
//!
//! # The container
//!
//! Flat, fixed stride, no pointers:
//!
//! ```text
//! words 0..7    tag, total bytes, version (1 = 1_0, 2 = 1_1), flags,
//!               parameter count, range count, static sampler count
//! then          parameters, 7 words each: type, visibility, register, space, first range, range count,
//!                                          constant count (0 unless the type is 32-bit constants)
//! then          ranges, 6 words each: kind, count, base register, space, flags, offset from table start
//! then          static samplers, 13 words each — `D3D12_STATIC_SAMPLER_DESC`, verbatim
//! ```
//!
//! The three counts are in the header, and that is a decision rather than an oversight. An earlier version of
//! this reader worked out how many parameters there were by reading until a word stopped looking like a type —
//! which silently misread the *first descriptor range* as a parameter, because a range's kind is 0, 1 or 2 and
//! those are all valid parameter types. The parse then succeeded and described the wrong signature. Counts the
//! writer states and the reader checks against the blob's own length cannot fail that way.
//!
//! Microsoft's format is fiddly because it has to round-trip C structs that contain pointers, so it stores
//! offsets and fixes them up. We carry no such constraint, and a flat container cannot be mispointed: parsing
//! it is a bounds check and a copy, with nothing to dereference. The pipeline path reads [`Layout`] directly,
//! which is the whole reason to have a format rather than a pile of bytes.
//!
//! # Two numbering facts, both read off the header
//!
//! `D3D12_ROOT_PARAMETER_TYPE` is `0` descriptor table, `1` 32-bit constants, `2` CBV, `3` SRV, `4` UAV —
//! **not** `CBV = 0`, which is what the name order suggests and what a wrong guess here would silently turn
//! into a constant buffer being bound as a descriptor table. And `D3D12_STATIC_SAMPLER_DESC` is thirteen words,
//! which is why a console sampler description is thirteen words in [`crate::descriptors`] too: the same
//! structure, one in a signature and one in the heap.
//!
//! # Console flag bits are kept
//!
//! Bits 24 and up of `Flags` are the console's own and mean nothing to PC. A working implementation drops them
//! because it hands the description to a PC driver, which would reject them. We keep them: nothing downstream
//! is a PC driver, and a flag the title set is information about what the title expects, which is the one
//! resource we cannot get back later.

use crate::{get_private_data, set_private_data, set_private_data_interface, set_name};
use kaicom::{self as com, Boxed, Header, HResult, Iid, Table};
use std::ffi::c_void;

/// `IID_ID3D10Blob`, which the header also names `IID_ID3DBlob`.
pub const IID_ROOT_SIGNATURE: Iid =
    com::guid(0xc54a_6b66, 0x72df, 0x4ee8, [0x8b, 0xe5, 0xa9, 0x46, 0xa1, 0x42, 0x92, 0x14]);

/// Four bytes that say this container is ours: `KRS1`.
pub const TAG: u32 = u32::from_le_bytes(*b"KRS1");
/// Header words: tag, size, version, flags, and the three counts.
pub const HEADER_WORDS: usize = 7;
/// Words per parameter, per the module docs.
pub const PARAM_WORDS: usize = 7;
/// Words per descriptor range.
pub const RANGE_WORDS: usize = 6;
/// Words per static sampler: `D3D12_STATIC_SAMPLER_DESC`, which is thirteen 32-bit fields.
pub const SAMPLER_WORDS: usize = 13;

/// Root signature versions, as the header numbers them: `1` for 1_0 and `2` for 1_1.
pub const VERSION_1_0: u32 = 1;
pub const VERSION_1_1: u32 = 2;

/// What a parameter binds. The header's numbering, which the doc comment explains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ParameterType {
    DescriptorTable = 0,
    Constants = 1,
    ConstantBuffer = 2,
    ShaderResource = 3,
    UnorderedAccess = 4,
}

impl ParameterType {
    fn from_u32(v: u32) -> Option<Self> {
        Some(match v {
            0 => ParameterType::DescriptorTable,
            1 => ParameterType::Constants,
            2 => ParameterType::ConstantBuffer,
            3 => ParameterType::ShaderResource,
            4 => ParameterType::UnorderedAccess,
            _ => return None,
        })
    }

}

/// One range inside a descriptor table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    /// 0 CBV, 1 SRV, 2 UAV, 3 sampler — the header's `D3D12_DESCRIPTOR_RANGE_TYPE`.
    pub kind: u32,
    pub count: u32,
    pub register: u32,
    pub space: u32,
    /// The 1_1 range flags: `DESCRIPTORS_VOLATILE` and friends. Zero in a 1_0 signature.
    pub flags: u32,
    /// `D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND` is `u32::MAX`, meaning "packed after the previous range".
    pub offset: u32,
}

/// One root parameter. A table's ranges live in [`Layout::ranges`], pointed at by index rather than by
/// address, which is the whole advantage of a flat container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parameter {
    pub kind: ParameterType,
    /// 0 all, 1 vertex, 2 hull, 3 domain, 4 geometry, 5 pixel, 6 amplify, 7 mesh.
    pub visibility: u32,
    pub register: u32,
    pub space: u32,
    /// Index into [`Layout::ranges`], and how many belong to this parameter.
    pub ranges: usize,
    pub range_count: usize,
    /// For a constants parameter: the number of 32-bit constants and the register they start at, kept in
    /// `register`/`space` as (count, register) is not enough — so the count rides in `range_count`.
    pub constants: u32,
}

/// A parsed root signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub version: u32,
    pub flags: u32,
    pub parameters: Vec<Parameter>,
    pub ranges: Vec<Range>,
    /// Static samplers, verbatim as the title filled the thirteen fields.
    pub samplers: Vec<[u32; SAMPLER_WORDS]>,
}

impl Default for Layout {
    /// An empty signature, and it has to carry a real version: a `Default` whose version word was 0 would
    /// build into a container our own reader refuses, which turns a convenience into a trap for whoever
    /// writes the next test or the next caller.
    fn default() -> Self {
        Self { version: VERSION_1_1, flags: 0, parameters: Vec::new(), ranges: Vec::new(), samplers: Vec::new() }
    }
}

/// Why a blob is not a root signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bad {
    /// Fewer bytes than the header needs.
    TooSmall(usize),
    /// The first word is not [`TAG`], so this is somebody else's serialized data — Microsoft's `RSG1`/`RSG2`
    /// would land here.
    NotOurs(u32),
    /// A version we do not emit.
    Version(u32),
    /// The counts say more data than the blob holds.
    Truncated {
        /// Words the container claims it needs.
        needed: usize,
        /// Words it actually has.
        have: usize,
    },
    /// A parameter type outside the five the header defines.
    ParameterType(u32),
    /// A table's ranges run past the end of the range array.
    RangesOutOfRange {
        /// The parameter whose ranges do not fit.
        parameter: usize,
    },
}

impl Bad {
    /// One line, for the log and for an error blob later.
    pub fn explain(self) -> String {
        match self {
            Bad::TooSmall(n) => format!("the root signature blob is {n} bytes, less than a header"),
            Bad::NotOurs(tag) => format!(
                "the root signature blob starts with {:?}, not our {:?} — it was serialized by something else \
                 and is not parsed as ours",
                tag.to_le_bytes(),
                TAG.to_le_bytes()
            ),
            Bad::Version(v) => format!("the root signature claims version {v}, which we never serialize"),
            Bad::Truncated { needed, have } => format!(
                "the root signature needs {needed} words and the blob holds {have}: it was cut short"
            ),
            Bad::ParameterType(t) => format!(
                "a root parameter has type {t}, and the header defines only 0 through 4 — a signature whose \
                 parameter kinds are unreadable cannot become a pipeline layout"
            ),
            Bad::RangesOutOfRange { parameter } => format!(
                "root parameter {parameter}'s descriptor ranges run past the end of the range array"
            ),
        }
    }
}

/// Words this container would need for this layout.
fn words_for(layout: &Layout) -> usize {
    HEADER_WORDS
        + layout.parameters.len() * PARAM_WORDS
        + layout.ranges.len() * RANGE_WORDS
        + layout.samplers.len() * SAMPLER_WORDS
}

/// Write a layout as our container.
///
/// The counts in the header are derived here rather than trusted, so a blob we hand the title can only ever
/// describe the data that follows it.
pub fn build(layout: &Layout) -> Vec<u8> {
    let total = words_for(layout);
    let mut words = vec![0u32; total];
    words[0] = TAG;
    words[1] = (total * 4) as u32;
    words[2] = layout.version;
    words[3] = layout.flags;
    words[4] = layout.parameters.len() as u32;
    words[5] = layout.ranges.len() as u32;
    words[6] = layout.samplers.len() as u32;

    // A table's ranges are appended in parameter order, so the first index is where the previous table ended.
    let at = HEADER_WORDS;
    let range_end = HEADER_WORDS + layout.parameters.len() * PARAM_WORDS;
    let mut next_range = 0usize;
    for (i, p) in layout.parameters.iter().enumerate() {
        let w = at + i * PARAM_WORDS;
        words[w] = p.kind as u32;
        words[w + 1] = p.visibility;
        words[w + 2] = p.register;
        words[w + 3] = p.space;
        words[w + 4] = next_range as u32;
        words[w + 5] = p.range_count as u32;
        words[w + 6] = p.constants;
        next_range += p.range_count;
    }
    for (i, r) in layout.ranges.iter().enumerate() {
        let w = range_end + i * RANGE_WORDS;
        words[w] = r.kind;
        words[w + 1] = r.count;
        words[w + 2] = r.register;
        words[w + 3] = r.space;
        words[w + 4] = r.flags;
        words[w + 5] = r.offset;
    }
    let sampler_end = range_end + layout.ranges.len() * RANGE_WORDS;
    for (i, s) in layout.samplers.iter().enumerate() {
        words[sampler_end + i * SAMPLER_WORDS..][..SAMPLER_WORDS].copy_from_slice(s);
    }

    let mut bytes = Vec::with_capacity(total * 4);
    for w in words {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    bytes
}

/// Read our container back.
///
/// Nothing is trusted until the bounds say it is there: the counts come from the title's serializer, and a
/// signature that lies about its own length must be refused rather than walked.
pub fn parse(bytes: &[u8]) -> Result<Layout, Bad> {
    // The tag is checked on four bytes, before any length: a blob that is not ours is *identified*, not
    // reported as short. An earlier order called Microsoft's `RSG1` "too small", which sent a reader looking
    // at the wrong thing entirely — the interesting fact about a foreign blob is whose it is.
    if bytes.len() < 4 {
        return Err(Bad::TooSmall(bytes.len()));
    }
    let word = |i: usize| u32::from_le_bytes([bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2], bytes[i * 4 + 3]]);
    if word(0) != TAG {
        return Err(Bad::NotOurs(word(0)));
    }
    if bytes.len() < HEADER_WORDS * 4 {
        return Err(Bad::TooSmall(bytes.len()));
    }
    let version = word(2);
    if version != VERSION_1_0 && version != VERSION_1_1 {
        return Err(Bad::Version(version));
    }
    let total = word(1) as usize;
    if total != bytes.len() {
        return Err(Bad::Truncated { needed: total / 4, have: bytes.len() / 4 });
    }
    let available = total / 4;
    let (params, range_count, samplers) = (word(4) as usize, word(5) as usize, word(6) as usize);
    let needed = HEADER_WORDS + params * PARAM_WORDS + range_count * RANGE_WORDS + samplers * SAMPLER_WORDS;
    if needed > available {
        return Err(Bad::Truncated { needed, have: available });
    }

    let mut parameters = Vec::with_capacity(params.min(4096));
    for i in 0..params {
        let w = HEADER_WORDS + i * PARAM_WORDS;
        let kind = match ParameterType::from_u32(word(w)) {
            Some(k) => k,
            None => return Err(Bad::ParameterType(word(w))),
        };
        let (start, count) = (word(w + 4) as usize, word(w + 5) as usize);
        if start.checked_add(count).is_none_or(|end| end > range_count) {
            return Err(Bad::RangesOutOfRange { parameter: i });
        }
        parameters.push(Parameter {
            kind,
            visibility: word(w + 1),
            register: word(w + 2),
            space: word(w + 3),
            ranges: start,
            range_count: count,
            constants: word(w + 6),
        });
    }

    let mut ranges = Vec::with_capacity(range_count.min(4096));
    let at = HEADER_WORDS + params * PARAM_WORDS;
    for i in 0..range_count {
        let w = at + i * RANGE_WORDS;
        ranges.push(Range {
            kind: word(w),
            count: word(w + 1),
            register: word(w + 2),
            space: word(w + 3),
            flags: word(w + 4),
            offset: word(w + 5),
        });
    }

    let mut samplers_out = Vec::with_capacity(samplers.min(1024));
    let at = at + range_count * RANGE_WORDS;
    for i in 0..samplers {
        let w = at + i * SAMPLER_WORDS;
        let mut s = [0u32; SAMPLER_WORDS];
        for (slot, j) in s.iter_mut().zip(0..SAMPLER_WORDS) {
            *slot = word(w + j);
        }
        samplers_out.push(s);
    }
    // The parameter table indices were checked against the stated range count as they were read; the stated
    // counts were checked against the blob's length above. Nothing here dereferences a word the bounds have
    // not already agreed to.
    Ok(Layout { version, flags: word(3), parameters, ranges, samplers: samplers_out })
}

/// A root signature the title made.
///
/// It keeps both the parsed [`Layout`] and the bytes it came from: the bytes are what a deserializer hands
/// back to a caller that asks for the blob again, and the layout is what the pipeline path reads. Keeping the
/// bytes costs a few hundred bytes per signature and saves having to be able to re-serialize exactly.
#[repr(C)]
pub struct RootSignature {
    header: Header,
    device: *const Header,
    layout: Layout,
    bytes: Vec<u8>,
}

// SAFETY: the header is the first field, which is what the trait asks for.
unsafe impl Boxed for RootSignature {
    fn header(&mut self) -> &mut Header {
        &mut self.header
    }
}

impl RootSignature {
    /// The parsed layout, which is what a pipeline layout is built from.
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// The bytes this was made from.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

fn answers(iid: &Iid) -> bool {
    *iid == com::IID_UNKNOWN
        || *iid == crate::fence::IID_OBJECT
        || *iid == crate::fence::IID_PAGEABLE
        || *iid == crate::fence::IID_DEVICE_CHILD
        || *iid == IID_ROOT_SIGNATURE
}

/// `ID3D12RootSignature` is `IUnknown` plus the object and device-child methods and nothing else, so all
/// eight slots are real and none needs a refusal behind it.
pub static TABLE: Table<8> = Table([
    query_interface as *const (),
    com::add_ref as *const (),
    com::release_boxed::<RootSignature> as *const (),
    get_private_data as *const (),
    set_private_data as *const (),
    set_private_data_interface as *const (),
    set_name as *const (),
    get_device as *const (),
]);

/// Slot 0.
///
/// # Safety
///
/// `this` must be a [`RootSignature`] this layer created; `iid` and `out` live or null.
pub unsafe extern "system" fn query_interface(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    if out.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: checked non-null above.
    let slot = unsafe { &mut *out };
    *slot = core::ptr::null();
    let Some(want) = (unsafe { iid.as_ref() }) else {
        return com::E_POINTER;
    };
    if !answers(want) {
        return com::E_NOINTERFACE;
    }
    // SAFETY: `this` is the caller's contract, and a signature answers only interfaces it implements.
    unsafe { com::add_ref(this) };
    *slot = this;
    com::S_OK
}

/// Slot 7 of the device-child interface: which device made this signature.
///
/// # Safety
///
/// `this` must be a [`RootSignature`] this layer created; `iid` and `out` live or null.
pub unsafe extern "system" fn get_device(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract.
    let device = unsafe { &*(this as *const RootSignature) }.device;
    if device.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: a device header, which is what slot 16 was called with.
    unsafe { crate::query_interface(device, iid, out) }
}

/// The first few root signatures are printed: their shape decides what the pipeline path has to support, and
/// only a run says what the title asks for.
static SPOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const SPOKEN_CAP: u64 = 6;

/// `CreateRootSignature` — device slot 16.
///
/// # Safety
///
/// `blob` is `size` bytes of what our serializer wrote, or null; `iid` and `out` live or null.
pub unsafe extern "system" fn create_root_signature(
    this: *const Header,
    _nodes: u32,
    blob: *const u8,
    size: usize,
    iid: *const Iid,
    out: *mut *mut c_void,
) -> HResult {
    if out.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: checked non-null above.
    let slot = unsafe { &mut *out };
    *slot = core::ptr::null_mut();
    if blob.is_null() || size == 0 {
        return com::E_INVALIDARG;
    }
    let Some(want) = (unsafe { iid.as_ref() }) else {
        return com::E_POINTER;
    };
    if !answers(want) {
        return com::E_NOINTERFACE;
    }
    // SAFETY: the caller's contract — `blob` and `size` describe a live buffer.
    let bytes = unsafe { std::slice::from_raw_parts(blob, size) };
    let layout = match parse(bytes) {
        Ok(layout) => layout,
        Err(bad) => {
            println!("device: CreateRootSignature refused — {}", bad.explain());
            return com::E_INVALIDARG;
        }
    };

    let tables = layout
        .parameters
        .iter()
        .filter(|p| p.kind == ParameterType::DescriptorTable)
        .count();
    let spoken = SPOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if spoken < SPOKEN_CAP {
        println!(
            "device: root signature — version {}, {} parameters ({tables} descriptor tables), \
             {} static samplers, flags {:#x}",
            if layout.version == VERSION_1_1 { "1.1" } else { "1.0" },
            layout.parameters.len(),
            layout.samplers.len(),
            layout.flags
        );
    }

    let root = Box::new(RootSignature {
        header: Header::new(&TABLE, 0),
        device: this,
        layout,
        bytes: bytes.to_vec(),
    });
    let obj = Box::into_raw(root);
    // SAFETY: the header belongs to the object we just made.
    unsafe { com::add_ref(obj as *const Header) };
    *slot = obj as *mut c_void;
    com::S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(count: usize) -> Parameter {
        Parameter {
            kind: ParameterType::DescriptorTable,
            visibility: 0,
            register: 0,
            space: 0,
            ranges: 0,
            range_count: count,
            constants: 0,
        }
    }

    fn range(kind: u32, count: u32, register: u32) -> Range {
        Range { kind, count, register, space: 0, flags: 0, offset: u32::MAX }
    }

    #[test]
    fn a_signature_survives_the_round_trip() {
        let layout = Layout {
            version: VERSION_1_1,
            flags: 0x8000_0000 | 0x4,
            parameters: vec![
                Parameter {
                    kind: ParameterType::ConstantBuffer,
                    visibility: 5,
                    register: 0,
                    space: 1,
                    ranges: 0,
                    range_count: 0,
                    constants: 0,
                },
                table(2),
            ],
            ranges: vec![range(1, 32, 0), range(2, 1, 1)],
            samplers: vec![[3, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 2, 0]],
        };
        let bytes = build(&layout);
        assert_eq!(bytes.len(), words_for(&layout) * 4, "the size the header states is the size it has");
        assert_eq!(parse(&bytes).expect("ours parses"), layout, "including the console flag bit");
    }

    #[test]
    fn the_container_is_pinned_by_bytes_and_not_only_by_our_own_writer() {
        // If `build` and `parse` shared a wrong idea, the round trip above would still pass. These are the
        // offsets from the module comment, written out by hand.
        let bytes: Vec<u8> = [
            TAG, 20 * 4, VERSION_1_0, 0x10, 1, 1, 0, // header: tag, bytes, version, flags, 1 param, 1 range, 0 samplers
            2, 5, 3, 1, 0, 0, 0,                     // a CBV, pixel-visible, register 3 space 1, no ranges
            7, 8, 9, 10, 11, 12,                     // the range, field by field
        ]
        .into_iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
        let layout = parse(&bytes).expect("one CBV parameter and one range");
        assert_eq!((layout.parameters[0].kind, layout.parameters[0].visibility), (ParameterType::ConstantBuffer, 5));
        assert_eq!((layout.parameters[0].register, layout.parameters[0].space), (3, 1));
        assert_eq!(
            layout.ranges,
            vec![Range { kind: 7, count: 8, register: 9, space: 10, flags: 11, offset: 12 }]
        );
    }

    #[test]
    fn a_range_index_past_the_stated_range_array_is_its_own_refusal() {
        // A parameter that claims ranges the container does not carry: the bounds are against the *stated*
        // range count, so this is caught before any range word is read.
        // Well-formed in size — header, one parameter, one range — so the refusal is about the index and not
        // about the length: the parameter claims ranges 9..12 of a one-range array.
        let mut bytes: Vec<u8> = [TAG, 20 * 4, VERSION_1_0, 0, 1, 1, 0, 0, 0, 0, 0, 9, 3, 0, 0, 1, 0, 0, 0, u32::MAX]
            .into_iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        assert_eq!(parse(&bytes), Err(Bad::RangesOutOfRange { parameter: 0 }));
        bytes[7 * 4 + 4 * 4..7 * 4 + 5 * 4].copy_from_slice(&0u32.to_le_bytes());
        bytes[7 * 4 + 5 * 4..7 * 4 + 6 * 4].copy_from_slice(&1u32.to_le_bytes());
        assert!(parse(&bytes).is_ok(), "range 0 of 1 is what the container actually has");
    }

    #[test]
    fn tables_point_at_their_own_slice_of_the_range_array() {
        let layout = Layout {
            version: VERSION_1_1,
            flags: 0,
            parameters: vec![
                Parameter { ranges: 0, range_count: 1, ..table(1) },
                Parameter { ranges: 1, range_count: 2, ..table(2) },
            ],
            ranges: vec![range(0, 1, 0), range(1, 1, 1), range(2, 1, 2)],
            samplers: vec![],
        };
        let back = parse(&build(&layout)).expect("two tables");
        // The writer assigns ranges in order, so the second table starts where the first ended.
        assert_eq!((back.parameters[0].ranges, back.parameters[0].range_count), (0, 1));
        assert_eq!((back.parameters[1].ranges, back.parameters[1].range_count), (1, 2));
        assert_eq!(back.ranges[2].register, 2, "and the ranges themselves are in order");
    }

    #[test]
    fn somebody_elses_blob_is_refused_with_its_own_bytes_shown() {
        // Microsoft's serializer's tags, which appear nowhere in the title or in the DLL that calls our
        // deserializer — and if one ever did, this is the check that says so instead of misparsing it.
        for tag in [u32::from_le_bytes(*b"RSG1"), u32::from_le_bytes(*b"RSG2")] {
            let bytes: Vec<u8> = [tag, 16, VERSION_1_0, 0].into_iter().flat_map(|w| w.to_le_bytes()).collect();
            assert_eq!(parse(&bytes), Err(Bad::NotOurs(tag)));
            assert!(Bad::NotOurs(tag).explain().contains("not our"), "the reason says whose blob it expected");
        }
    }

    #[test]
    fn a_short_or_lied_about_length_is_refused_rather_than_walked() {
        let layout = Layout { version: VERSION_1_0, flags: 0, parameters: vec![table(1)], ranges: vec![range(0, 1, 0)], samplers: vec![] };
        let bytes = build(&layout);
        assert_eq!(parse(&bytes[..8]), Err(Bad::TooSmall(8)));
        // Cut the tail off: the header still says twelve words.
        let mut short = bytes.clone();
        short.truncate(bytes.len() - 4);
        assert!(matches!(parse(&short), Err(Bad::Truncated { .. })));
        // A version we never write.
        let mut wrong = bytes.clone();
        wrong[8..12].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(parse(&wrong), Err(Bad::Version(9)));
    }

    #[test]
    fn an_unknown_parameter_type_stops_the_parse_because_no_layout_can_come_of_it() {
        let mut bytes: Vec<u8> = [TAG, 14 * 4, VERSION_1_0, 0, 1, 0, 0, 17, 0, 0, 0, 0, 0, 0]
            .into_iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        assert_eq!(parse(&bytes), Err(Bad::ParameterType(17)));
        // The type is read before anything the parameter claims, so a garbage type is caught even when the
        // rest of the record looks plausible.
        bytes[7 * 4..8 * 4].copy_from_slice(&0u32.to_le_bytes());
        assert!(parse(&bytes).is_ok(), "with a real type the same bytes are a valid signature");
    }

    #[test]
    fn a_signature_is_created_and_queried_through_the_devices_own_slot() {
        let layout = Layout { version: VERSION_1_0, flags: 0, parameters: vec![table(0)], ranges: vec![], samplers: vec![] };
        let bytes = build(&layout);
        let mut out: *mut c_void = core::ptr::null_mut();
        // SAFETY: our bytes, our out pointer, our interface identifier.
        let hr = unsafe {
            create_root_signature(core::ptr::null(), 0, bytes.as_ptr(), bytes.len(), &IID_ROOT_SIGNATURE, &mut out)
        };
        assert_eq!(hr, com::S_OK);
        assert!(!out.is_null());
        let root = out.cast::<RootSignature>();
        // SAFETY: the object we just made; one release through the table that owns it.
        let left = unsafe { com::release_boxed(root) };
        assert_eq!(left, 0, "the test held the only reference");
    }

    #[test]
    fn a_bad_blob_fails_the_call_rather_than_handing_back_an_empty_signature() {
        let mut out: *mut c_void = 0x1234 as *mut c_void;
        let junk: Vec<u8> = [0u8; 32].to_vec();
        // SAFETY: live bytes; the out pointer is ours and must be nulled by the refusal.
        let hr = unsafe {
            create_root_signature(core::ptr::null(), 0, junk.as_ptr(), junk.len(), &IID_ROOT_SIGNATURE, &mut out)
        };
        assert_eq!(hr, com::E_INVALIDARG);
        assert!(out.is_null(), "a refused call leaves nothing for the title to use");
    }

    #[test]
    fn an_unknown_interface_is_declined_and_a_null_out_pointer_is_caught() {
        let bytes = build(&Layout::default());
        let other = com::guid(0x5a5a_5a5a, 0x5a5a, 0x5a5a, [0x5a; 8]);
        let mut out: *mut c_void = core::ptr::null_mut();
        // SAFETY: live bytes and pointers.
        assert_eq!(
            unsafe { create_root_signature(core::ptr::null(), 0, bytes.as_ptr(), bytes.len(), &other, &mut out) },
            com::E_NOINTERFACE
        );
        // SAFETY: a null out pointer, which the call must not write through.
        assert_eq!(
            unsafe {
                create_root_signature(core::ptr::null(), 0, bytes.as_ptr(), bytes.len(), &IID_ROOT_SIGNATURE, core::ptr::null_mut())
            },
            com::E_POINTER
        );
    }

    #[test]
    fn an_empty_default_signature_is_still_a_signature() {
        // `D3D12SerializeVersionedRootSignature` of a description with nothing in it is legal, and titles do
        // it for compute-only work.
        let bytes = build(&Layout::default());
        assert_eq!(bytes.len(), HEADER_WORDS * 4, "a header and nothing else");
        assert_eq!(parse(&bytes).expect("empty parses"), Layout::default());
    }
}
