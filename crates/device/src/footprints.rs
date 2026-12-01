//! `GetCopyableFootprints` — how a resource's bytes are laid out in a copy buffer.
//!
//! This is a pure function of a description, and the title calls it before every texture upload or readback to
//! size and stride its own staging memory. Answering it wrong does not fail: it produces a picture sheared by
//! whatever the pitch difference is, which is the kind of bug that costs days because nothing is broken — the
//! image is just wrong and every number in the log is plausible.
//!
//! # The two alignments, and why they are not the one `xg` measures
//!
//! `xg`'s linear layouts pad a row to [`xg::LINEAR_ALIGN`] = 32, which is what the console's *texture* layouts
//! were measured to want. This function is about something else: a CPU-side staging buffer the title walks
//! itself, where the documented rules are `D3D12_TEXTURE_DATA_PITCH_ALIGNMENT` = 256 for a row and
//! `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT` = 512 for each subresource's start, with depth/stencil planes at 512
//! for the row as well. Reusing `xg`'s chain here would have been the obvious shortcut and an eightfold error on
//! every pitch, which is exactly the sheared-image failure this module exists to avoid. The constants are named
//! after the documented rules, not copied from a number that happened to be nearby.
//!
//! # Where the rules came from
//!
//! The shape of the answer — subresources placed at 512, row pitch aligned per plane, `rows` counting block rows
//! rather than texel rows, `row_size` the bytes a row actually uses rather than the pitch, unknown sizes answered
//! with the documented all-ones — was read off a working implementation of this title rather than deduced, because
//! the difference between "all ones" and "zero" is the difference between the title noticing and the title copying
//! from address zero. The dimension numbers are the ones `xg` uses and the Windows header agrees with
//! (`1` buffer, `2`/`3` texture 1D/2D, `4` texture 3D); if the title's numbering were different the depth answer
//! would be the thing that showed it, since pitch and rows do not depend on it.

use kaicom::Header;

/// `D3D12_PLACED_SUBRESOURCE_FOOTPRINT`: an offset, then the footprint.
///
/// `RowPitch` is a `UINT` on both platforms, not a 64-bit value, which is why the struct is 32 bytes and not 40.
/// A title that passed one of these back to us would read the fields at these offsets, so the size is asserted
/// rather than trusted.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlacedFootprint {
    /// Where this subresource begins in the buffer the caller is sizing.
    pub offset: u64,
    pub format: u32,
    /// Texels, rounded up to the format's block, as the documented structure reports them.
    pub width: u32,
    pub height: u32,
    /// 1 for everything but a 3D texture, where it is the depth of that mip.
    pub depth: u32,
    pub row_pitch: u32,
}

const _: () = assert!(core::mem::size_of::<PlacedFootprint>() == 32);
const _: () = assert!(std::mem::offset_of!(PlacedFootprint, row_pitch) == 0x18);

/// `D3D12_TEXTURE_DATA_PITCH_ALIGNMENT`.
const ROW_ALIGN: u64 = 256;
/// The same, for a depth or stencil plane, which is the one documented exception.
const DEPTH_STENCIL_ROW_ALIGN: u64 = 512;
/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`, per subresource.
const PLACEMENT_ALIGN: u64 = 512;

const BUFFER: u32 = 1;
const TEXTURE_3D: u32 = 4;

/// What the documented interface reports when it cannot size something. Zeros would be a size, and the caller
/// has no way to tell one from the other.
const NO_FOOTPRINT: PlacedFootprint =
    PlacedFootprint { offset: 0, format: 0, width: u32::MAX, height: u32::MAX, depth: u32::MAX, row_pitch: u32::MAX };
const NO_ROWS: u32 = u32::MAX;
const NO_ROW_SIZE: u64 = u64::MAX;

/// Mip levels in a description, with `0` meaning "as many as fit", which is what the console does too.
fn mip_count(desc: &xg::ResourceDesc) -> u32 {
    if desc.mips != 0 {
        return u32::from(desc.mips);
    }
    let longest = desc.width.max(u64::from(desc.height)).max(1);
    1 + (63 - longest.leading_zeros())
}

/// Is this format one whose depth and stencil halves are copied separately?
///
/// The set is the documented depth-stencil family: the R24/R32-with-stencil typeless and normalized forms, and
/// the D24/D32 group. Each is reported per plane, in a format that describes that plane alone.
fn depth_stencil(format: u32) -> bool {
    matches!(format, 19..=22 | 44..=47)
}

/// One subresource: the footprint, the rows the caller should iterate, and the bytes a row uses.
///
/// `None` means the index is not a subresource of this description, or the format has no size we know. The index
/// splits as mip, then array slice, then plane, which is the order the copy interfaces walk them in.
pub fn subresource(desc: &xg::ResourceDesc, index: u32) -> Option<(PlacedFootprint, u32, u64)> {
    if desc.dimension == BUFFER {
        let width = u32::try_from(desc.width).ok()?;
        let pitch = u32::try_from(desc.width.next_multiple_of(ROW_ALIGN)).ok()?;
        let footprint =
            PlacedFootprint { offset: 0, format: 0, width, height: 1, depth: 1, row_pitch: pitch };
        return (index == 0).then_some((footprint, 1, desc.width));
    }

    let mips = mip_count(desc);
    let slices = if desc.dimension == TEXTURE_3D { 1 } else { u32::from(desc.depth_or_array).max(1) };
    let mip = index % mips;
    let plane = index / mips / slices;
    let planes = if depth_stencil(desc.format) { 2 } else { 1 };
    if plane >= planes {
        return None;
    }

    // A depth plane and a stencil plane are different shapes: the depth half is a 32-bit channel and the stencil
    // half a byte, and both want 512-byte rows. Reporting the resource's own format for either would size the
    // copy by the wrong element.
    let (format, row_align) = match (depth_stencil(desc.format), plane) {
        (true, 0) => (39u32, DEPTH_STENCIL_ROW_ALIGN),
        (true, 1) => (60, DEPTH_STENCIL_ROW_ALIGN),
        (false, 0) => (desc.format, ROW_ALIGN),
        _ => return None,
    };
    let info = xg::format_info(format)?;
    let block = u64::from(info.block.max(1));

    let width = (desc.width >> mip).max(1).next_multiple_of(block);
    let height = (u64::from(desc.height) >> mip).max(1).next_multiple_of(block);
    let depth = if desc.dimension == TEXTURE_3D {
        (u32::from(desc.depth_or_array) >> mip).max(1)
    } else {
        1
    };

    let row_size = width / block * u64::from(info.bytes);
    let pitch = u32::try_from(row_size.next_multiple_of(row_align)).ok()?;
    let rows = u32::try_from(height / block).ok()?;
    let footprint = PlacedFootprint {
        offset: 0,
        format,
        width: u32::try_from(width).ok()?,
        height: u32::try_from(height).ok()?,
        depth,
        row_pitch: pitch,
    };
    Some((footprint, rows, row_size))
}

/// Bytes a laid-out subresource occupies, which is the pitch for every row but the last: the final row stops at
/// the bytes it uses rather than at the padding that follows it.
fn extent(footprint: &PlacedFootprint, rows: u32, row_size: u64) -> u64 {
    let lines = u64::from(rows).saturating_mul(u64::from(footprint.depth.max(1)));
    u64::from(footprint.row_pitch).saturating_mul(lines.saturating_sub(1)).saturating_add(row_size)
}

/// `GetCopyableFootprints(desc, first, count, base, layouts, rows, row_sizes, total)` — device slot 38.
///
/// Every output pointer is optional, which is how the title asks only for the total. An answer this layer cannot
/// size is reported as all ones, per the documented interface, and the run is told once per call that some part
/// of it was not sized — a caller that silently received zeros would go on to copy from a buffer it never
/// allocated.
///
/// # Safety
///
/// `desc` is the title's description or null; each output pointer is null or has room for `count` entries.
pub unsafe extern "system" fn copyable_footprints(
    _this: *const Header,
    desc: *const xg::ResourceDesc,
    first: u32,
    count: u32,
    base: u64,
    layouts: *mut PlacedFootprint,
    rows: *mut u32,
    row_sizes: *mut u64,
    total: *mut u64,
) {
    // SAFETY: the caller's contract; a null description is tolerated and answers nothing.
    let desc = unsafe { desc.as_ref() };
    let mut end = base;
    let mut unknown_count = 0u32;
    for i in 0..count {
        // Widened, because `first + i` is the title's arithmetic and a description whose subresource range runs
        // off the end of `u32` is a wrong answer waiting to wrap into a valid-looking index.
        let index = u64::from(first) + u64::from(i);
        let one = index
            .try_into()
            .ok()
            .and_then(|index| desc.and_then(|desc| subresource(desc, index)));
        let (layout, row_count, row_size) = match one {
            Some((mut footprint, row_count, row_size)) => {
                let at = end.next_multiple_of(PLACEMENT_ALIGN);
                footprint.offset = at;
                end = at.saturating_add(extent(&footprint, row_count, row_size));
                (footprint, row_count, row_size)
            }
            None => {
                unknown_count += 1;
                (NO_FOOTPRINT, NO_ROWS, NO_ROW_SIZE)
            }
        };
        let i = i as usize;
        // SAFETY: each output pointer is the caller's contract, null or `count` wide.
        unsafe {
            if !layouts.is_null() {
                layouts.add(i).write(layout);
            }
            if !rows.is_null() {
                rows.add(i).write(row_count);
            }
            if !row_sizes.is_null() {
                row_sizes.add(i).write(row_size);
            }
        }
    }
    if unknown_count != 0 {
        println!(
            "device: GetCopyableFootprints could not size {unknown_count} of {count} subresources \
             (format {:?}, dimension {:?}); they are reported as all-ones, not as zero",
            desc.map(|d| d.format),
            desc.map(|d| d.dimension)
        );
    }
    if !total.is_null() {
        // SAFETY: the caller's contract.
        unsafe { *total = end.saturating_sub(base) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texture(format: u32, width: u64, height: u32, mips: u16) -> xg::ResourceDesc {
        xg::ResourceDesc {
            dimension: 3,
            width,
            height,
            depth_or_array: 1,
            mips,
            format,
            ..Default::default()
        }
    }

    #[test]
    fn a_row_is_padded_to_the_staging_rule_and_not_to_the_texture_one() {
        // 137 RGBA8 pixels is 548 bytes used; the staging rule takes the pitch to 768. Against `xg`'s 32-byte
        // texture alignment it would have been 576, and every row after the first would read 192 bytes off.
        let (fp, rows, row_size) = subresource(&texture(28, 137, 1, 1), 0).expect("sized");
        assert_eq!(row_size, 548);
        assert_eq!(u64::from(fp.row_pitch), 768);
        assert_eq!(rows, 1, "rows are texel rows when the format is one block wide");
    }

    #[test]
    fn a_block_format_counts_blocks_in_every_direction() {
        // BC1 (71): 8 bytes per 4x4 block. 256x256 is 64 block rows, 512 bytes used per row.
        let (fp, rows, row_size) = subresource(&texture(71, 256, 256, 1), 0).expect("sized");
        assert_eq!(row_size, 512);
        assert_eq!(u64::from(fp.row_pitch), 512);
        assert_eq!(rows, 64);
        assert_eq!(fp.height, 256, "the reported height is texels, not blocks");
    }

    #[test]
    fn an_odd_block_count_is_rounded_up_before_it_is_sized() {
        // 130 wide at 4x4 blocks is 33 blocks, which covers 132 texels. Truncating to 32 would drop a column.
        let (fp, _, row_size) = subresource(&texture(71, 130, 4, 1), 0).expect("sized");
        assert_eq!(fp.width, 132);
        assert_eq!(row_size, 33 * 8);
    }

    #[test]
    fn a_mip_chain_halves_and_never_reaches_zero() {
        let desc = texture(28, 64, 64, 3);
        let (mip0, rows0, _) = subresource(&desc, 0).expect("mip 0");
        let (mip1, rows1, _) = subresource(&desc, 1).expect("mip 1");
        let (mip2, rows2, _) = subresource(&desc, 2).expect("mip 2");
        assert_eq!((rows0, rows1, rows2), (64, 32, 16));
        assert_eq!((mip0.width, mip1.width, mip2.width), (64, 32, 16));
        // A 1x1 level of a 3x3 texture is still one block, not nothing.
        let tiny = texture(71, 2, 2, 2);
        let (last, rows, _) = subresource(&tiny, 1).expect("the 1x1 level");
        assert_eq!((last.width, last.height, rows), (4, 4, 1), "rounded up to the block, and one row");
    }

    #[test]
    fn levels_are_placed_where_the_placement_rule_puts_them() {
        // 64x64 RGBA8 is 16 384 bytes, which is already 512-aligned; a width that is not exercises the rounding.
        let desc = texture(28, 137, 2, 1);
        let mut layouts = [PlacedFootprint::default(); 1];
        let mut total = 0u64;
        // SAFETY: all three pointers are ours and `count` is 1.
        unsafe {
            copyable_footprints(std::ptr::null(), &desc, 0, 1, 7, layouts.as_mut_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), &mut total)
        };
        assert_eq!(layouts[0].offset, 512, "a base of 7 is not a legal placement");
        // The total spans from `base`, so it includes the padding between an illegal base and the first legal
        // placement. A caller passing 0 cannot see the difference, which is why the rule is easy to get wrong
        // and never reported: the same arithmetic here, with base 0, would be 1316 for the bytes and nothing more.
        assert_eq!(
            total,
            layouts[0].offset + extent(&layouts[0], 2, 548) - 7,
            "total = placement + extent, measured from the base the caller gave"
        );
        let mut from_zero = 0u64;
        // SAFETY: ours, and `count` is 1.
        unsafe {
            copyable_footprints(
                std::ptr::null(),
                &desc,
                0,
                1,
                0,
                layouts.as_mut_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut from_zero,
            )
        };
        assert_eq!(from_zero, extent(&layouts[0], 2, 548), "from base 0 the total is the extent alone");
    }

    #[test]
    fn the_last_row_stops_at_its_bytes_rather_than_at_its_padding() {
        // Two rows of 137 RGBA8: pitch 768 for the first, 548 used by the second.
        let (fp, rows, row_size) = subresource(&texture(28, 137, 2, 1), 0).expect("sized");
        assert_eq!(extent(&fp, rows, row_size), 768 + 548);
    }

    #[test]
    fn a_buffer_is_one_subresource_whose_rows_are_the_whole_extent() {
        let desc = xg::ResourceDesc { dimension: BUFFER, width: 1000, height: 1, ..Default::default() };
        let (fp, rows, row_size) = subresource(&desc, 0).expect("sized");
        assert_eq!((rows, row_size, fp.width), (1, 1000, 1000));
        assert_eq!(u64::from(fp.row_pitch), 1024, "padded to the staging rule all the same");
        assert!(subresource(&desc, 1).is_none(), "and there is no second subresource of a buffer");
    }

    #[test]
    fn a_depth_stencil_resource_is_sized_by_plane_and_not_by_its_own_format() {
        // D24_UNORM_S8_UINT (45): the depth half is a 32-bit channel and the stencil half a byte, and both are
        // copied on 512-byte rows. Sizing either by the resource's own format gets one of them wrong.
        let desc = texture(45, 256, 256, 1);
        let (depth, depth_rows, depth_row) = subresource(&desc, 0).expect("the depth plane");
        assert_eq!(depth.format, 39, "the depth plane is reported as a 32-bit typeless format");
        assert_eq!((depth_rows, depth_row), (256, 1024));
        assert_eq!(u64::from(depth.row_pitch), 1024);
        let (stencil, stencil_rows, stencil_row) = subresource(&desc, 1).expect("the stencil plane");
        assert_eq!(stencil.format, 60, "the stencil plane is a byte per texel");
        assert_eq!((stencil_rows, stencil_row), (256, 256));
        assert_eq!(u64::from(stencil.row_pitch), 512, "and its row is padded to the depth-stencil rule, not to 256");
        assert!(subresource(&desc, 2).is_none(), "there are two planes and no third");
    }

    #[test]
    fn something_that_cannot_be_sized_is_all_ones_and_said_out_loud() {
        // Format 0 is UNKNOWN: no element size, so no pitch. Zero here would be a size the caller trusts.
        let desc = texture(0, 64, 64, 1);
        let mut layouts = [PlacedFootprint::default(); 2];
        let mut rows = [0u32; 2];
        let mut sizes = [0u64; 2];
        let mut total = 99u64;
        // SAFETY: every pointer is ours and sized for two.
        unsafe {
            copyable_footprints(
                std::ptr::null(),
                &desc,
                0,
                2,
                0,
                layouts.as_mut_ptr(),
                rows.as_mut_ptr(),
                sizes.as_mut_ptr(),
                &mut total,
            )
        };
        assert_eq!(layouts[0], NO_FOOTPRINT);
        assert_eq!(rows, [NO_ROWS; 2]);
        assert_eq!(sizes, [NO_ROW_SIZE; 2]);
        assert_eq!(total, 0, "nothing was placed, so nothing is needed — which is a different claim from all-ones");
    }

    #[test]
    fn every_output_pointer_is_optional() {
        let desc = texture(28, 64, 64, 1);
        let mut total = 0u64;
        // SAFETY: only `total` is live, and the function is documented to accept nulls for the rest.
        unsafe {
            copyable_footprints(std::ptr::null(), &desc, 0, 1, 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut total)
        };
        assert_eq!(total, 16384, "the total alone is a question the title is allowed to ask");
        // SAFETY: a null description and a null total answer nothing without dereferencing either.
        unsafe {
            copyable_footprints(std::ptr::null(), std::ptr::null(), 0, 1, 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
        };
    }

    #[test]
    fn an_array_reports_one_slice_and_counts_the_slices_it_has() {
        // 4 slices of 16x16 RGBA8, one mip: subresources 0..4 are the slices, and 4 is nothing.
        let desc = xg::ResourceDesc { dimension: 3, width: 16, height: 16, depth_or_array: 4, mips: 1, format: 28, ..Default::default() };
        for slice in 0..4 {
            let (fp, rows, row_size) = subresource(&desc, slice).expect("a slice");
            assert_eq!((fp.width, fp.height, fp.depth, rows, row_size), (16, 16, 1, 16, 64));
        }
        assert!(subresource(&desc, 4).is_none(), "and there are exactly as many as the array size says");
    }
}
