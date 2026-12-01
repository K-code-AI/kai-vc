//! The command list — the interface the title records a frame into.
//!
//! Handing one out is not rendering. What we serve is the object's life: it can be created, reference
//! counted, asked its type, closed and reset. Everything that would put work on the card refuses, by
//! name, once. That is deliberate and it is the reason this file is mostly a name table:
//!
//! A refusal that says which method it refused turns the first launch into a specification. The title
//! records a frame in a specific order against a specific subset of these slots, and nothing we can
//! read statically says which — the reference layer implements around seventy of them, and a title that
//! never calls `DispatchMeshX` does not need it today. So the log says `DrawInstanced (slot 12) refused`
//! the first time, and the list of those lines *is* the work order, in the order the title wants it.
//!
//! # The slot numbers here are the console's, and the header's are not
//!
//! `ID3D12GraphicsCommandListVtbl` in the local Windows header ends at slot 59 and puts
//! `SetDescriptorHeaps` at 28. The console's table puts it at 32, with `BeginQuery`, `EndQuery` and
//! `ResolveQueryData` at 28 to 30 where the PC has them at 52 to 54 — the console ordering is not the
//! PC ordering with extras appended; methods moved. The names below therefore come from a working
//! implementation's own slot test, which pins each name to the offset the console uses, and where that
//! source is silent the slot gets `slot N` rather than a name borrowed from a table that has already
//! proved it disagrees. A wrong name in a log is worse than no name: it sends the next reader to the
//! wrong method with confidence.
//!
//! The reference keeps two tables, one for the older console list and one for the newer. One table
//! serves both here, because the difference between them is slots we do not yet answer, and a refusal
//! looks the same at either offset.

use crate::fence::{IID_DEVICE_CHILD, IID_OBJECT, IID_PAGEABLE};
use crate::{get_private_data, set_name, set_private_data, set_private_data_interface};
use kaicom::{self as com, Boxed, Header, HResult, Iid, Table, guid};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

/// The list interfaces a command list answers, in the order the reference lists them: those whose
/// identifiers are the same as on PC, then the console's own two newer ones, which are what this title
/// asks for.
///
/// The first is checked against the published PC identifier for `ID3D12GraphicsCommandList`
/// (`7116d91c-e7e4-47ce-b8c6-ec8168f437e5`), which is the corroborating signal that the rest of the
/// list is what it claims to be. We answer all of them with the same table, so we do not need to know
/// which of the last two is `List5` and which is `List6` — and rather than guess a name for each, they
/// are kept in the order they were found and named by position.
pub static LIST_IIDS: [Iid; 8] = [
    guid(0x7116_d91c, 0xe7e4, 0x47ce, [0xb8, 0xc6, 0xec, 0x81, 0x68, 0xf4, 0x37, 0xe5]),
    guid(0x5b16_0d0f, 0xac1b, 0x4185, [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55]),
    guid(0x5531_03fb, 0x1fe7, 0x4557, [0xbb, 0x38, 0x94, 0x6d, 0x7d, 0x0e, 0x7c, 0xa7]),
    guid(0x38c3_e585, 0xff17, 0x412c, [0x91, 0x50, 0x4f, 0xc6, 0xf9, 0xd7, 0x2a, 0x28]),
    guid(0x6fda_83a7, 0xb84c, 0x4e38, [0x9a, 0xc8, 0xc7, 0xbd, 0x22, 0x01, 0x6b, 0x3d]),
    guid(0x8754_318e, 0xd3a9, 0x4541, [0x98, 0xcf, 0x64, 0x5b, 0x50, 0xdc, 0x48, 0x74]),
    guid(0x5505_0859, 0x4024, 0x474c, [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74]),
    guid(0xc382_7890, 0x4024, 0x474c, [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74]),
];

/// A command list: a type, a device, and whether it is open.
///
/// Nothing else, and that is the state of the art here. Recording starts when there is something to
/// record into; until then an open list is a list that has not been told to do anything, which is what
/// `Close` and `Reset` are about.
#[repr(C)]
pub struct CommandList {
    header: Header,
    device: *const Header,
    kind: u32,
    /// `true` once `Close` has been called and until `Reset` opens it again. `ExecuteCommandLists` on a
    /// closed list is what a title does every frame, so the state is worth keeping even though nothing
    /// acts on it yet: it is the difference between "the title never closed it" and "the title closed it
    /// and we threw the work away", which are different bugs.
    closed: bool,
    resets: AtomicU64,
}

const _: () = assert!(std::mem::offset_of!(CommandList, header) == 0);

unsafe impl Boxed for CommandList {
    fn header(&mut self) -> &mut Header {
        &mut self.header
    }
}

/// Slot 7, `GetDevice(REFIID, void**)`: the device that made this list, answering for itself.
///
/// The field is read through this module's own type rather than at a shared offset, because the offset
/// at which a `device` word sits is a property of each object, not a rule.
///
/// # Safety
///
/// `this` must be a [`CommandList`] this layer created.
pub unsafe extern "system" fn get_device(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract.
    let device = unsafe { &*(this as *const CommandList) }.device;
    if device.is_null() {
        // Only reachable when a test built a list with no device. A title's list always has one.
        return com::E_POINTER;
    }
    // SAFETY: the caller's contract on `iid` and `out`; `query_interface` takes the reference on success.
    unsafe { crate::query_interface(device, iid, out) }
}

/// The device child methods, answered the way every other object in this layer answers them.
fn answers(iid: &Iid) -> bool {
    *iid == com::IID_UNKNOWN
        || *iid == IID_OBJECT
        || *iid == IID_PAGEABLE
        || *iid == IID_DEVICE_CHILD
        || LIST_IIDS.contains(iid)
}

/// Slot 0.
///
/// # Safety
///
/// `this` must be a [`CommandList`] this layer created, and `iid`/`out` live or null.
pub unsafe extern "system" fn query_interface(
    this: *const Header,
    iid: *const Iid,
    out: *mut *const Header,
) -> HResult {
    // SAFETY: the caller's contract; a null identifier answers nothing.
    let known = unsafe { iid.as_ref() }.is_some_and(answers);
    if !known {
        // SAFETY: the caller's contract allows a null out pointer; a null one is not written.
        if let Some(slot) = unsafe { out.as_mut() } {
            *slot = core::ptr::null();
        }
        return com::E_NOINTERFACE;
    }
    // SAFETY: the caller's contract on `out`, and `known` means the identifier is one we answer.
    unsafe { com::answer(iid, Some(this), out) }
}

/// Slot 8, `GetType`: the type the title created this list as.
///
/// # Safety
///
/// `this` must be a [`CommandList`] this layer created, and `out` a writable `u32` or null.
pub unsafe extern "system" fn type_of(this: *const Header, out: *mut u32) -> HResult {
    if out.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: the caller's contract on both pointers.
    let (list, slot) = unsafe { (&*(this as *const CommandList), &mut *out) };
    *slot = list.kind;
    com::S_OK
}

/// Slot 9, `Close`: the title says it has finished recording. Nothing was recorded, so nothing is
/// flushed; the state is kept so a later log line can say which of the two failure shapes this is.
///
/// # Safety
///
/// `this` must be a [`CommandList`] this layer created.
pub unsafe extern "system" fn close(this: *const Header) -> HResult {
    // SAFETY: the caller's contract. The write goes through a raw pointer because the object is shared
    // by reference and `&self` would not allow it; a command list is single-threaded by contract — the
    // same contract the real interface has, which forbids recording on one list from two threads.
    unsafe { (this as *mut CommandList).as_mut() }.map_or(com::E_POINTER, |list| {
        list.closed = true;
        com::S_OK
    })
}

/// Slot 10, `Reset(allocator, initial_pipeline_state)`: back to open.
///
/// Neither argument is read. The allocator is the console's object and the pipeline state may be null
/// by contract; reading either to "remember" it would mean dereferencing a pointer whose meaning we have
/// not verified, which is the exact mistake that turned a slot name into memory corruption once already.
///
/// # Safety
///
/// `this` must be a [`CommandList`] this layer created.
pub unsafe extern "system" fn reset(
    this: *const Header,
    _allocator: *const Header,
    _pipeline: *const Header,
) -> HResult {
    // SAFETY: the caller's contract, as in `close`.
    unsafe { (this as *mut CommandList).as_mut() }.map_or(com::E_POINTER, |list| {
        list.closed = false;
        list.resets.fetch_add(1, Ordering::Relaxed);
        com::S_OK
    })
}

/// The console's name for a slot, where one is known. `None` means no source on this machine says, and
/// the refusal says so rather than borrowing a name from the PC table.
pub fn slot_name(slot: usize) -> Option<&'static str> {
    Some(match slot {
        0 => "QueryInterface",
        1 => "AddRef",
        2 => "Release",
        3 => "GetPrivateData",
        4 => "SetPrivateData",
        5 => "SetPrivateDataInterface",
        6 => "SetName",
        7 => "GetDevice",
        8 => "GetType",
        9 => "Close",
        10 => "Reset",
        11 => "ClearState",
        12 => "DrawInstanced",
        13 => "DrawIndexedInstanced",
        14 => "Dispatch",
        15 => "CopyBufferRegion",
        16 => "CopyTextureRegion",
        17 => "CopyResource",
        18 => "CopyTiles",
        19 => "ResolveSubresource",
        20 => "IASetPrimitiveTopology",
        21 => "RSSetViewports",
        22 => "RSSetScissorRects",
        23 => "OMSetBlendFactor",
        24 => "OMSetStencilRef",
        25 => "SetPipelineState",
        26 => "ResourceBarrier",
        27 => "ExecuteBundle",
        28 => "BeginQuery",
        29 => "EndQuery",
        30 => "ResolveQueryData",
        32 => "SetDescriptorHeaps",
        33 => "SetComputeRootSignature",
        34 => "SetGraphicsRootSignature",
        35 => "SetComputeRootDescriptorTable",
        36 => "SetGraphicsRootDescriptorTable",
        37 => "SetComputeRoot32BitConstant",
        38 => "SetGraphicsRoot32BitConstant",
        39 => "SetComputeRoot32BitConstants",
        40 => "SetGraphicsRoot32BitConstants",
        41 => "SetComputeRootConstantBufferView",
        42 => "SetGraphicsRootConstantBufferView",
        43 => "SetComputeRootShaderResourceView",
        44 => "SetGraphicsRootShaderResourceView",
        45 => "SetComputeRootUnorderedAccessView",
        46 => "SetGraphicsRootUnorderedAccessView",
        47 => "IASetIndexBuffer",
        48 => "IASetVertexBuffers",
        50 => "OMSetRenderTargets",
        51 => "ClearDepthStencilView",
        52 => "ClearRenderTargetView",
        53 => "ClearUnorderedAccessViewUint",
        54 => "ClearUnorderedAccessViewFloat",
        61 => "ExecuteIndirect",
        62 => "CopyMemoryToMemoryX",
        70 => "OMSetDepthBoundsX",
        71 => "Write32BitValueBottomOfPipeX",
        72 => "Write64BitValueBottomOfPipeX",
        73 => "Wait32BitValueX",
        74 => "Wait64BitValueX",
        75 => "SetPixelShaderDepthForceZOrderX",
        80 => "DispatchX",
        85 => "CopyTextureRegionX",
        86 => "CopyResourceX",
        100 => "DispatchMeshX",
        101 => "DriverHintX",
        126 => "RSSetShadingRate",
        129 => "DispatchMesh",
        131 => "SyncTopOfPipeX",
        132 => "SyncBottomOfPipeX",
        139 => "ResetX",
        142 => "OMSetSampleMaskX",
        146 => "Barrier",
        148 => "AllocateFromCommandAllocatorX",
        _ => return None,
    })
}

/// The refusal every unserved slot gets: `E_NOTIMPL`, and one line naming the slot.
///
/// It reads nothing but the object pointer, which is what makes one function safe across slots whose
/// signatures differ — a refusal that tried to interpret arguments would be guessing at layouts this
/// file has no evidence for.
///
/// # Safety
///
/// `this` must be a valid pointer or null; nothing is read from it.
pub unsafe extern "system" fn missing<const SLOT: usize>(this: *const Header) -> HResult {
    let _ = this;
    let word = SLOT / 64;
    let bit = 1u64 << (SLOT % 64);
    let said_before = SEEN[word].fetch_or(bit, Ordering::Relaxed);
    let first = said_before & bit == 0;
    if first {
        match slot_name(SLOT) {
            Some(name) => println!(
                "command list: {name} (slot {slot}, offset {offset:#x}) refused — nothing records this yet",
                slot = SLOT,
                offset = SLOT * 8
            ),
            None => println!(
                "command list: slot {slot} (offset {offset:#x}) refused — no known name for it",
                slot = SLOT,
                offset = SLOT * 8
            ),
        }
    }
    com::E_NOTIMPL
}

/// 160 slots in three words, so "have we said this one" is an atomic `or` rather than a lock on a path a
/// title may take once per draw. One array for the whole module, so that `announced` reports what
/// `missing` actually set rather than a second copy that could only ever disagree with it.
static SEEN: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

/// Whether a refusal has been printed. Public so a test can assert the once-only promise rather than
/// reading the log.
pub fn announced(slot: usize) -> bool {
    let word = slot / 64;
    let bit = 1u64 << (slot % 64);
    SEEN[word].load(Ordering::Relaxed) & bit != 0
}

/// The command list's table. 160 slots because the console's list interface has at least 150, and a
/// title reaching past the end of a short table calls whatever pointer follows it in `.rodata` — the
/// failure this project's fence table had, in a louder form.
///
/// Every slot the console names and we do not serve gets its **own** instantiation of [`missing`], which
/// is why the list below is spelled out: the slot number is a const generic, and one shared function
/// could not say which of the 149 it was. A null slot would be worse than any of this — it is a call to
/// address zero, the one failure that cannot be logged.
macro_rules! refusals {
    ($f:expr, $($slot:literal),+ $(,)?) => {
        $($f[$slot] = missing::<$slot> as *const ();)+
    };
}

pub static TABLE: Table<{ crate::SLOTS }> = {
    let mut t = Table([std::ptr::null(); crate::SLOTS]);
    let f = &mut t.0;
    f[0] = query_interface as *const ();
    f[1] = com::add_ref as *const ();
    f[2] = com::release_boxed::<CommandList> as *const ();
    f[3] = get_private_data as *const ();
    f[4] = set_private_data as *const ();
    f[5] = set_private_data_interface as *const ();
    f[6] = set_name as *const ();
    f[7] = get_device as *const ();
    f[8] = type_of as *const ();
    f[9] = close as *const ();
    f[10] = reset as *const ();
    refusals!(f, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 115, 116, 117, 118, 119, 120, 121, 122, 123, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134, 135, 136, 137, 138, 139, 140, 141, 142, 143, 144, 145, 146, 147, 148, 149, 150, 151, 152, 153, 154, 155, 156, 157, 158, 159);
    t
};

/// `CreateCommandList(node_mask, type, allocator, iid, out)` — device slot 12.
///
/// The node mask is ignored. This layer has one node, and a title that asked the second one for work
/// would be told so by the refusal on every slot that work would land on.
///
/// The allocator is not retained. Keeping a pointer to an object whose console-side lifetime rules we
/// have not verified, in order to do nothing with it, is a reference we would have to reason about
/// forever and a benefit to nobody.
///
/// # Safety
///
/// `this` must be the device this layer handed out; `iid` and `out` follow the console's contract.
pub unsafe extern "system" fn create_command_list(
    this: *const Header,
    _node: u32,
    kind: u32,
    _allocator: *const Header,
    iid: *const Iid,
    out: *mut *mut c_void,
) -> HResult {
    if out.is_null() {
        return com::E_POINTER;
    }
    // SAFETY: checked non-null above.
    let slot = unsafe { &mut *out };
    *slot = std::ptr::null_mut();
    let known = unsafe { iid.as_ref() }.is_some_and(answers);
    if !known {
        return com::E_NOINTERFACE;
    }
    // A list of any type is handed out, including the types this layer cannot serve, because the title
    // creates a copy queue and an compute queue at start-up whether or not it draws with them, and a
    // refusal at creation is a crash rather than a feature that does not run.
    let list = Box::new(CommandList {
        header: Header::new(&TABLE, 0),
        device: this,
        kind,
        closed: false,
        resets: AtomicU64::new(0),
    });
    let obj = Box::into_raw(list);
    // SAFETY: the header belongs to the object just made, and this is the reference the title is handed.
    unsafe { com::add_ref(obj as *const Header) };
    *slot = obj as *mut c_void;
    com::S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_the_size_the_console_interface_needs() {
        assert_eq!(TABLE.0.len(), 160, "the console's list has at least 150 slots");
        for (index, name) in [
            (0, "QueryInterface"),
            (1, "AddRef"),
            (2, "Release"),
            (7, "GetDevice"),
            (8, "GetType"),
            (9, "Close"),
            (10, "Reset"),
        ] {
            assert!(!TABLE.0[index].is_null(), "{name} at {index} must be answered");
        }
        // The offsets the reference pins: GetType 0x40, Close 0x48, Reset 0x50.
        assert_eq!(8 * 8, 0x40);
        assert_eq!(9 * 8, 0x48);
        assert_eq!(10 * 8, 0x50);
    }

    #[test]
    fn every_slot_past_the_tenth_refuses_and_says_which() {
        for slot in 11..TABLE.0.len() {
            assert!(!TABLE.0[slot].is_null(), "slot {slot} must not be a null jump");
            // SAFETY: the refusal reads nothing but the pointer, which is null on purpose.
            let hr = unsafe {
                std::mem::transmute::<*const (), unsafe extern "system" fn(*const Header) -> HResult>(
                    TABLE.0[slot],
                )(std::ptr::null())
            };
            assert_eq!(hr, com::E_NOTIMPL, "slot {slot} refuses with a failure, not a crash");
        }
        assert!(announced(12), "DrawInstanced is named in the log");
        assert!(announced(149), "and so is a slot with no known name");
    }

    #[test]
    fn a_list_answers_its_own_identifiers_and_nobody_elses() {
        let list = Box::new(CommandList {
            header: Header::new(&TABLE, 1),
            device: std::ptr::null(),
            kind: 0,
            closed: false,
            resets: AtomicU64::new(0),
        });
        let this = &list.header;
        for iid in LIST_IIDS.iter() {
            let mut out: *const Header = std::ptr::null();
            // SAFETY: `this` is a real list header and `out` is ours.
            let hr = unsafe { query_interface(this, iid, &mut out) };
            assert_eq!(hr, com::S_OK, "the title asks for one of these");
            assert_eq!(out, this);
        }
        let stranger = guid(0x1234_5678, 0, 0, [0; 8]);
        let mut out: *const Header = &list.header;
        // SAFETY: as above.
        let hr = unsafe { query_interface(this, &stranger, &mut out) };
        assert_eq!(hr, com::E_NOINTERFACE);
        assert!(out.is_null(), "a refusal leaves a null, not the previous value");
    }

    #[test]
    fn the_type_the_title_asked_for_is_the_type_it_is_told() {
        for kind in 0..5u32 {
            let list = Box::new(CommandList {
                header: Header::new(&TABLE, 1),
                device: std::ptr::null(),
                kind,
                closed: false,
                resets: AtomicU64::new(0),
            });
            let mut got = 99u32;
            // SAFETY: a real list and a real out word.
            let hr = unsafe { type_of(&list.header, &mut got) };
            assert_eq!(hr, com::S_OK);
            assert_eq!(got, kind, "a direct, a bundle and a compute queue are not the same thing");
        }
    }

    #[test]
    fn closing_and_resetting_moves_the_list_between_two_states() {
        let list = Box::new(CommandList {
            header: Header::new(&TABLE, 1),
            device: std::ptr::null(),
            kind: 0,
            closed: false,
            resets: AtomicU64::new(0),
        });
        let this = &list.header;
        // SAFETY: a real list.
        unsafe {
            assert_eq!(close(this), com::S_OK);
            assert_eq!(reset(this, std::ptr::null(), std::ptr::null()), com::S_OK);
            assert_eq!(reset(this, std::ptr::null(), std::ptr::null()), com::S_OK);
        }
        assert!(!list.closed, "a reset reopens it");
        assert_eq!(list.resets.load(Ordering::Relaxed), 2, "and every reset is counted");
    }

    #[test]
    fn a_creation_that_cannot_be_answered_leaves_the_callers_slot_null() {
        let mut out: *mut c_void = &mut 0u8 as *mut u8 as *mut c_void;
        // SAFETY: the device pointer is what `create` never dereferences; the rest are ours.
        let hr = unsafe {
            create_command_list(
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
                std::ptr::null(),
                &mut out,
            )
        };
        assert_eq!(hr, com::E_NOINTERFACE, "a null identifier is not one we answer");
        assert!(out.is_null(), "and the caller's slot is nulled rather than left holding junk");
        // SAFETY: a null out pointer is refused before anything else is read.
        let hr = unsafe {
            create_command_list(std::ptr::null(), 0, 0, std::ptr::null(), &LIST_IIDS[0], std::ptr::null_mut())
        };
        assert_eq!(hr, com::E_POINTER);
    }

    #[test]
    fn a_created_list_is_the_object_that_answers_the_table() {
        let mut out: *mut c_void = std::ptr::null_mut();
        // SAFETY: ours on both sides.
        let hr = unsafe {
            create_command_list(std::ptr::null(), 0, 2, std::ptr::null(), &LIST_IIDS[0], &mut out)
        };
        assert_eq!(hr, com::S_OK);
        assert!(!out.is_null());
        let list = unsafe { &*(out as *const CommandList) };
        assert_eq!(list.kind, 2);
        // The object's first word is a pointer to the table under test, read the way the CPU that is
        // about to call through it reads it.
        let table = unsafe { *(out as *const *const *const ()) };
        assert!(std::ptr::eq(table as *const _, &TABLE.0 as *const _), "the object answers this table");
        // SAFETY: the title's own way out, through slot 2 of the table we just checked.
        unsafe {
            let release = std::mem::transmute::<
                *const (),
                unsafe extern "system" fn(*mut CommandList) -> u32,
            >(*TABLE.0[2..].as_ptr().cast::<*const ()>());
            assert_eq!(release(out.cast()), 0, "the last reference frees it");
        }
    }
}
