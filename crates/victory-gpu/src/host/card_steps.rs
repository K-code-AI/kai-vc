//! Steps of a submission that read title memory flights in the air may
//! still write, done on the card in the flights' order instead of on the
//! CPU after a wait for them (`VICTORY_CARD_STEPS`, see [`stage`]).

use std::sync::Arc;

use super::*;
use crate::shadow::Shadow;

/// The stage (`VICTORY_CARD_STEPS`; off by default): `1` constant buffers
/// of descriptor tables (`Step::Fill` with a slot of its own), `2` the
/// title's buffer copies (`Step::Copy`) too, with the steps of the same
/// submission that depend on them. Only with the relay's second stage
/// (`relay_exact`).
///
/// Why: eleven dispatches a frame (the skinning passes, in two early
/// submissions) write through a view of the title's whole 174 MB heap, at
/// places they read out of job records in buffers: no bound of what they
/// write is known before they ran (frame capture replay2: 17af15c4015cb4b6,
/// 55679a0547649d0b, 89d08e561897d4e5, fdd56d97a806bcca and three more,
/// all through one view at offset 5920 of the title's bindless table). The
/// title's ring of constants lies in the same heap. One constant buffer of
/// 480 bytes and one copy of 20 KiB a frame, at a new place of the ring
/// each time, waited for these passes to land: 25-30 ms of a 105 ms frame,
/// the submitting thread standing (run record-1; with `VICTORY_FILL_TITLE=1`
/// in run relaycopy-1 the copy alone took over the wait).
///
/// What is done: a list of ours goes to the card in front of the
/// submission's lists, in the same call. It copies the bytes read from the
/// host copy that the flights write into a buffer of ours, and from there
/// to the destination's host copy (a copy), or the fill's descriptor slot
/// is pointed at that buffer (a fill; the slot is the fill's alone, the
/// root signatures say such descriptors are volatile, and the list that
/// names it has not gone to the card).
///
/// Why that is the value the CPU would have read after the wait. After the
/// wait title memory holds, for every byte read, what the title wrote, or
/// what the last of the flights that wrote it wrote (the landings put it
/// there, in order). The host copy on the card holds the same when our list
/// runs: every flight that may write one of these bytes writes this same
/// host copy ([`holder`]: a write through another host copy, a read-back
/// or a value written behind a flight there, and the old wait is taken),
/// they are all ahead of our list on the queue, and the title's own bytes
/// are brought up to date by a refresh step of our list, which is prepared
/// like any other list's (also under flights' declared writes:
/// `stale_under_flights`, which settles if it cannot). Nothing of this
/// submission writes these bytes earlier than our list: the steps are done
/// in front of all its lists in either case, and among themselves in the
/// order they stand in wherever one depends on another: [`plan`] takes
/// every copy and fill of the submission that writes what a taken one
/// reads or writes, or reads what a taken one writes. Every draw that
/// reads a buffer view of the heap relies on the same refresh and the same
/// order; what is new is only that a constant buffer and a copy do too.
/// Where a page is not mapped the host copy may hold other bytes than the
/// CPU's copy would have left: refused.
///
/// For a copy's destination our list declares a shader write, exactly the
/// bytes copied, after a refresh of them: from there on it is what any
/// shader's write is. The relay compares, and puts what changed into title
/// memory before the title is told anything of this flight (its
/// bottom-of-pipe writes and fences come after, in order); CPU steps of
/// later submissions that read it find it declared and wait, or are done
/// here. Refused: a step of the submission that cannot be taken (a texture,
/// vertices expanded, a fill of memory of another kind) reads the
/// destination behind the copy, or a refresh brings another host copy of it
/// up to date ([`plan`], [`elsewhere`]). While such a copy is in the air a
/// submission that refreshes another host copy of its destination, or
/// reads it in a step that is not checked otherwise, waits for it
/// ([`copied_read`]); with the copy done on the CPU it was there at once.
///
/// What stage 2 does not see: code of ours that reads title memory away
/// from a submission's steps (the pass over textures picked by index, while
/// a list is recorded). With the CPU's copy such a read of the destination
/// found the bytes at once; now it finds them when the flight has landed.
/// The landing tells the guards (`crate::watch::landing`), so a texture
/// made from older bytes is made again. This is why stage 2 is its own.
pub(super) fn stage() -> u32 {
    static STAGE: OnceLock<u32> = OnceLock::new();
    *STAGE.get_or_init(|| match std::env::var("VICTORY_CARD_STEPS").ok().as_deref() {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    })
}

/// Whether a copy at its place in a list ([`place`]) is only in the way of
/// what is done on the card in front of the lists if that stands behind it in
/// them (`VICTORY_PLACED_ORDER=0` restores checking anywhere in the submission),
/// and a submission where it does is cut behind the copy's list ([`cut_for`]).
///
/// The fills of constant buffers read the title's ring (7,500 a frame in the
/// opening), and one copy of a few hundred bytes a frame writes into it at its
/// place in a list. The whole submission was refused for it, and stood 40 to
/// 60 ms until the flights had landed (run n19).
fn placed_order() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PLACED_ORDER") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PLACED_ORDER").is_none_or(|v| v != "0"))
}

/// Whether a fill behind a copy at its place in a list that reads only bytes the copy writes is
/// done on the card out of the bytes the copy reads (`VICTORY_PLACED_READS=1`; off: the
/// submission is refused for it, [`BEHIND_PLACED`], and waits until the flights have landed).
///
/// In the boat cutscene of the opening this was the one reason submissions were refused for:
/// 0.2 to 0.5 of them a frame, each a wait of about 30 ms for the card, 9 to 14 ms of every
/// frame of the submitting thread (runs v2q and cloud4, 2026-11-27, RTX 4070 SUPER: 37.9 ms a
/// frame where the title asks for 33.3).
fn placed_reads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PLACED_READS"))
}

/// Whether a fill behind a copy at its place in a list that reads only bytes
/// the copy writes is given them directly from the copy's destination host
/// copy on the card (`VICTORY_PLACED_FILLS=1`, which takes [`placed_order`]
/// with it; off by default: falls back to [`placed_reads`] or waits for the
/// flights, as before).
///
/// Unlike [`placed_reads`], this does not copy from the placed copy's source
/// ahead of the lists: it points the fill's own constant-buffer descriptor
/// slot at the destination shadow on the card, behind the copy's
/// `wait_for_all` barrier (`place.rs`). That avoids an extra GPU copy and
/// also handles placed copies whose source has no host copy on the card.
/// On an RTX 3060 12 GB (Series X, 1440p) this reduced card-steps refusals
/// from 0.8-1.0 to 0.00 per frame, `waiting_flights` from 72 ms to 0.1 ms,
/// and median frametime from 192.6 ms to 100.8 ms.
fn placed_fills() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PLACED_FILLS"))
}

/// Fills of `does` that stand behind a copy at its place, read nothing but bytes it writes and
/// would have to be done on the card (flights write what the copy reads or writes, or what
/// the fill reads): they are made to read the same bytes where the copy takes them from.
/// Returns how many.
///
/// A fill done on the card is done in front of all the lists, the copy at its place in one:
/// the fill would read the destination as it was before the copy. What the copy puts there
/// is its source as the submission finds it (so the CPU does it too, when the submission
/// waits: [`place::Placed`] puts the source's bytes into title memory, the fill reads them
/// there), and that the card holds in front of the lists.
///
/// Left as it is, and refused as before: a fill that reads more than the copy wrote, one
/// whose memory cannot be given bytes on the card, and one with a buffer copy between the
/// copy at its place and itself that writes what either of them reads.
fn read_behind_placed(does: &mut [Does], written: &[(usize, usize)]) -> usize {
    let placed: Vec<(usize, (usize, usize), usize)> = does
        .iter()
        .enumerate()
        .filter_map(|(i, d)| match *d {
            Does::Placed { dst, src, len } => Some((i, (dst, dst + len), src)),
            _ => None,
        })
        .collect();
    if placed.is_empty() {
        return 0;
    }
    let mut moved = 0;
    for i in 0..does.len() {
        let Does::Fill { src, len, asked, to: true } = does[i] else {
            continue;
        };
        // From the fill back: each copy at its place whose bytes it reads (a copy may read
        // what one ahead of it wrote).
        let (mut at, mut before, mut waits) = (src, i, asked);
        let found = loop {
            let Some(&(p, to, from)) = placed.iter().rev().find(|&&(p, to, _)| p < before && meet(to, (at, at + len))) else {
                break before < i;
            };
            let copies = &does[p + 1..before];
            let between =
                |range: (usize, usize)| copies.iter().any(|d| matches!(*d, Does::Copy { dst, len: n, .. } if meet((dst, dst + n), range)));
            if at < to.0 || at + len > to.1 || between((at, at + len)) {
                break false;
            }
            waits |= touches(written, to.0, to.1) || touches(written, from, from + (to.1 - to.0));
            (at, before) = (from + (at - to.0), p);
            if between((at, at + len)) {
                break false;
            }
        };
        // (Nothing in the air writes any of it: title memory has the copy's bytes, the CPU's
        // fill reads them there.)
        if found && waits {
            does[i] = Does::Fill { src: at, len, asked: true, to: true };
            moved += 1;
        }
    }
    if moved > 0 {
        DONE[4].fetch_add(moved as u64, Ordering::Relaxed);
    }
    moved
}

/// Why a submission whose fills read where a copy at its place does ([`read_behind_placed`]) is
/// refused all the same.
const PLACED_READER: &str = "a step other than a fill done on the card reads what a copy at its place writes";

/// Whether a step reads the destination of a copy at its place whose source or destination
/// flights may write: title memory does not hold that copy's bytes until they have landed
/// (`place::Placed`), so a texture, expanded vertices, a buffer copy or a fill that reads them
/// there reads what was there before. Without [`read_behind_placed`] the fills behind the copy
/// had the submission refused, and it waited; with them out of the way nothing did.
/// Seen as one character's skin drawn as coloured noise for some seconds in the opening (runs
/// d1 and rel2b of 2026-11-27, not in v5q and v6q with the same switches).
fn placed_read_on_cpu(does: &[Does], written: &[(usize, usize)]) -> bool {
    does.iter().enumerate().any(|(p, d)| {
        let Does::Placed { dst, src, len } = *d else {
            return false;
        };
        if !touches(written, src, src + len) && !touches(written, dst, dst + len) {
            return false;
        }
        let to = (dst, dst + len);
        does.iter().enumerate().any(|(i, r)| match *r {
            Does::Read { from, to: end, .. } => meet((from, end), to),
            Does::Copy { src, len: n, .. } | Does::Fill { src, len: n, .. } => meet((src, src + n), to),
            Does::Placed { src, len: n, .. } => i != p && meet((src, src + n), to),
            _ => false,
        })
    })
}

/// Why [`plan`] refuses for [`place`].
const BEHIND_PLACED: &str = "a copy at its place in a list writes what it reads, or reads or writes what it writes";

/// The bytes of our buffer between reading and writing: what one submission
/// may do this way (each place read once, however many fills take it).
const BETWEEN: u64 = 4 << 20;

/// The most steps of a submission done this way.
const MOST: usize = 12288;

/// How a fill's bytes get where its list reads them, if the card brings
/// them.
#[derive(Clone)]
pub(super) enum FillTo {
    /// A descriptor slot that shows the fill's memory, and nothing else does
    /// (title heap, slot): it is made to show our buffer instead.
    Slot(usize, u32),
    /// A buffer the card can write, filled from its beginning.
    Buffer(ID3D12Resource),
}

/// Title memory something in the air writes: the host copy it goes through
/// (`None`: none, the bytes reach title memory when the flight lands), from,
/// to, and whether it is the destination of a copy done here.
pub(super) struct Writer {
    shadow: Option<Arc<Shadow>>,
    from: usize,
    to: usize,
    copy: bool,
}

/// What `items` of the line write.
pub(super) fn writers(items: &[Late]) -> Vec<Writer> {
    let mut out = Vec::new();
    for item in items {
        match item {
            Late::Run(flight) => {
                for (shadow, ranges) in &flight.back {
                    out.extend(ranges.iter().map(|&(from, to)| Writer {
                        shadow: Some(shadow.clone()),
                        from,
                        to,
                        copy: false,
                    }));
                }
                for &i in &flight.order {
                    for &(_, at, [row, rows, pitch]) in &flight.lists[i].host().deferred().backs {
                        out.push(Writer {
                            shadow: None,
                            from: at,
                            to: at + rows.saturating_sub(1) * pitch + row,
                            copy: false,
                        });
                    }
                }
                out.extend(flight.own.iter().flat_map(Taken::copied));
            }
            Late::Write(at, _, bytes) => out.push(Writer {
                shadow: None,
                from: *at,
                to: *at + *bytes,
                copy: false,
            }),
            Late::Signal(..) => {}
        }
    }
    out
}

/// The destinations of copies done here that have not landed.
pub(super) fn copies(line: &Line) -> Vec<Writer> {
    if stage() < 2 {
        return Vec::new();
    }
    let flying = line.line.iter().filter_map(|l| match l {
        Late::Run(flight) => flight.own.as_ref(),
        _ => None,
    });
    let landing = line.landing.iter().filter(|w| w.copy).map(|w| Writer {
        shadow: w.shadow.clone(),
        ..*w
    });
    flying.flat_map(Taken::copied).chain(landing).collect()
}

/// Whether `runs` refresh another host copy of a destination in `copies`,
/// or read it in a step that flights are not waited for otherwise
/// (`Step::Host`): that reads title memory, where the copy is not yet.
pub(super) fn copied_read(copies: &[Writer], runs: &[&HostList]) -> bool {
    if copies.is_empty() {
        return false;
    }
    runs.iter().any(|list| {
        list.deferred().copies.iter().any(|step| match step {
            Step::Refresh(shadow, at, len) => copies
                .iter()
                .any(|w| w.from < *at + *len && *at < w.to && w.shadow.as_ref().is_none_or(|s| !Arc::ptr_eq(s, shadow))),
            Step::Host(_, (from, to)) => copies.iter().any(|w| w.from < *to && *from < w.to),
            Step::Plane((at, len), _) => copies.iter().any(|w| w.from < at.saturating_add(*len) && *at < w.to),
            _ => false,
        })
    })
}

/// What a step of a submission does to title memory, as the plan sees it.
/// `asked`: flights in the air stop it from being done on the CPU now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Does {
    Copy { dst: usize, src: usize, len: usize, asked: bool },
    /// `to`: its memory can be given the bytes on the card.
    Fill { src: usize, len: usize, asked: bool, to: bool },
    /// Another read on the CPU (a texture, vertices expanded).
    Read { from: usize, to: usize, asked: bool },
    /// A refresh of a host copy (named by its address).
    Refresh { shadow: usize, from: usize, to: usize },
    /// A copy that its list does on the card ([`place`]).
    Placed { dst: usize, src: usize, len: usize },
    /// Anything, anywhere.
    Run,
}

fn meet(a: (usize, usize), b: (usize, usize)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// The bytes `d` reads and writes as a copy or a fill (empty ranges for
/// what it does not).
fn reads_writes(d: &Does) -> Option<((usize, usize), (usize, usize))> {
    match *d {
        Does::Copy { dst, src, len, .. } => Some(((src, src + len), (dst, dst + len))),
        Does::Fill { src, len, .. } => Some(((src, src + len), (0, 0))),
        _ => None,
    }
}

fn touched(ranges: &[(usize, usize)], r: (usize, usize)) -> bool {
    touches(ranges, r.0, r.1)
}

/// The steps of `does` (by place) to be done on the card, in order, each
/// with its level; or why not. All that are asked for, and every copy and
/// fill that is in the way of one that is done there: it writes what that
/// one reads or writes, or reads what it writes, whichever comes first. So
/// what is left on the CPU writes none of their bytes, and reads of them
/// only what a taken copy has not been told to write yet: bytes a step
/// ahead of it reads, in title memory as it is.
///
/// `behind`: for [`BEHIND_PLACED`], the copy at its place and the first step
/// behind it that is in its way.
///
/// Steps of a level are done together, every read before every write; a
/// step that writes what an earlier one reads or writes, or reads what it
/// writes, is of a higher level. Our list does them level by level.
///
/// With `serve` ([`placed_fills`]) also the taken fills behind a copy at its
/// place that read only bytes it writes, as `(fill, copy)` in `served`: such
/// a fill is left out of what is done in front of the lists and is in no
/// copy's way. The copy is the last one ahead of the fill that writes any of
/// its bytes, and nothing else behind the copy reads its bytes on the CPU.
/// The caller leaves served fills to the CPU no more than taken ones.
fn plan_with(
    does: &[Does],
    stage: u32,
    by_order: bool,
    serve: bool,
    behind: &mut Option<(usize, usize)>,
    served: &mut Vec<(usize, usize)>,
) -> Result<Vec<(usize, u32)>, &'static str> {
    let takes = |d: &Does| match *d {
        Does::Copy { .. } if stage < 2 => Err("a buffer copy (VICTORY_CARD_STEPS=2 does it on the card)"),
        Does::Fill { to: false, .. } => Err("a fill of memory the card cannot be given the bytes of"),
        _ => Ok(()),
    };
    let mut taken = vec![false; does.len()];
    let (mut read, mut written) = (Vec::new(), Vec::new());
    let mut more = Vec::new();
    for (i, d) in does.iter().enumerate() {
        match *d {
            Does::Run => return Err("a step of ours runs"),
            Does::Read { asked: true, .. } => return Err("a texture reads it"),
            Does::Copy { asked: true, .. } | Does::Fill { asked: true, .. } => more.push(i),
            _ => {}
        }
    }
    while !more.is_empty() {
        // (Joined once for the round: one by one the 2,800 fills of a frame
        // sorted the ranges each time, 16 ms of the submitting thread.)
        let (mut reads, mut writes) = (Vec::new(), Vec::new());
        for i in std::mem::take(&mut more) {
            takes(&does[i])?;
            taken[i] = true;
            if let Some((r, w)) = reads_writes(&does[i]) {
                if w.0 < w.1 && meet(r, w) {
                    return Err("a copy onto itself");
                }
                reads.push(r);
                writes.push(w);
            }
        }
        join_ranges(&mut read, reads);
        if writes.iter().any(|w| w.0 < w.1) {
            join_ranges(&mut written, writes);
        }
        if taken.iter().filter(|t| **t).count() > MOST {
            return Err("too many steps depend on it");
        }
        for (i, d) in does.iter().enumerate() {
            // A fill that cannot be taken is looked at below.
            if taken[i] || matches!(d, Does::Fill { to: false, .. }) {
                continue;
            }
            if let Some((r, w)) = reads_writes(d)
                && (touched(&written, r) || touched(&written, w) || touched(&read, w))
            {
                more.push(i);
            }
        }
    }
    let mut given = vec![false; does.len()];
    if serve {
        served_fills(does, &taken, served);
        for &(i, _) in served.iter() {
            given[i] = true;
        }
    }
    // A copy at its place in a list comes after what is done in front of all
    // of them: as it should after the steps ahead of it, but not after those
    // behind it that read or write its bytes.
    for (p, d) in does.iter().enumerate() {
        if let Does::Placed { dst, src, len } = *d
            && (touched(&read, (dst, dst + len)) || touched(&written, (dst, dst + len)) || touched(&written, (src, src + len)))
        {
            let (to, from) = ((dst, dst + len), (src, src + len));
            let in_the_way = |i: usize| {
                !given[i]
                    && reads_writes(&does[i]).is_some_and(|(r, w)| meet(r, to) || w.0 < w.1 && (meet(w, to) || meet(w, from)))
            };
            let found = (p + 1..does.len()).find(|&i| taken[i] && in_the_way(i));
            *behind = found.map(|i| (p, i));
            if !by_order || found.is_some() {
                return Err(BEHIND_PLACED);
            }
        }
    }
    let order: Vec<usize> = (0..does.len()).filter(|&i| taken[i] && !given[i]).collect();
    // What stays on the CPU and reads what an earlier taken copy writes
    // would read it too early.
    let mut behind: Vec<(usize, usize)> = Vec::new();
    for (i, d) in does.iter().enumerate() {
        if taken[i] {
            if let Some((_, w)) = reads_writes(d)
                && w.0 < w.1
            {
                join_ranges(&mut behind, [w]);
            }
            continue;
        }
        match *d {
            Does::Read { from, to, .. } if touched(&behind, (from, to)) => {
                return Err("a texture or expanded vertices read what it writes");
            }
            Does::Fill { src, len, .. } if touched(&behind, (src, src + len)) => {
                return Err("a fill of memory the card cannot be given the bytes of reads what it writes");
            }
            _ => {}
        }
    }
    let mut out: Vec<(usize, u32)> = Vec::with_capacity(order.len());
    // The copies among them, which alone put others behind them or have to
    // stand behind others.
    let mut copies: Vec<usize> = Vec::new();
    for &i in &order {
        let Some((r, w)) = reads_writes(&does[i]) else {
            continue;
        };
        let writes = w.0 < w.1;
        let mut level = 0;
        // Behind what writes what this reads or writes, and, if this
        // writes, behind what reads it.
        // (Not boxed: a box for each of 3,200 fills a frame was half of this.)
        let (mut every, mut of_copies) = (0..out.len(), copies.iter().copied());
        let ahead: &mut dyn Iterator<Item = usize> = if writes { &mut every } else { &mut of_copies };
        for k in ahead {
            let (j, at): (usize, u32) = out[k];
            let Some((jr, jw)) = reads_writes(&does[j]) else {
                continue;
            };
            if at >= level && (meet(jw, r) || meet(jw, w) || meet(jr, w)) {
                level = at + 1;
            }
        }
        if writes {
            copies.push(out.len());
        }
        out.push((i, level));
    }
    Ok(out)
}

/// For [`plan_with`]: the fills of `does` that are `taken` and read only bytes
/// that the last copy at its place ahead of them writes, as `(fill, copy)`, in
/// `served`. Not by a copy whose bytes something behind it that stays on the
/// CPU reads (including another placed copy that may read from CPU memory):
/// that reads title memory, where the copy's bytes are only after the flights
/// have landed.
fn served_fills(does: &[Does], taken: &[bool], served: &mut Vec<(usize, usize)>) {
    // Each copy at its place: where it stands, what it writes, and whether it
    // can serve. (One or two a submission, against thousands of fills.)
    let placed: Vec<(usize, (usize, usize), bool)> = does
        .iter()
        .enumerate()
        .filter_map(|(p, d)| match *d {
            Does::Placed { dst, len, .. } => Some((p, (dst, dst + len))),
            _ => None,
        })
        .map(|(p, to)| {
            let read_on_cpu = does.iter().enumerate().skip(p + 1).any(|(i, d)| {
                !taken[i]
                    && match *d {
                        Does::Read { from, to: end, .. } => meet((from, end), to),
                        Does::Placed { src, len: n, .. } => meet((src, src + n), to),
                        _ => reads_writes(d).is_some_and(|(r, _)| meet(r, to)),
                    }
            });
            (p, to, !read_on_cpu)
        })
        .collect();
    if !placed.iter().any(|&(.., can)| can) {
        return;
    }
    for (i, d) in does.iter().enumerate() {
        let Does::Fill { src, len, .. } = *d else {
            continue;
        };
        let reads = (src, src + len);
        if !taken[i] || len == 0 {
            continue;
        }
        // The last copy at its place ahead of it that writes any of its
        // bytes; one that cannot serve leaves it where it was.
        let last = placed.iter().rev().find(|&&(p, to, _)| p < i && meet(to, reads));
        if let Some(&(p, to, true)) = last
            && to.0 <= reads.0
            && reads.1 <= to.1
        {
            served.push((i, p));
        }
    }
}

/// Whether a refresh of `does` brings a host copy other than `shadow` up to
/// date in `[from, to)`.
fn elsewhere(does: &[Does], shadow: usize, from: usize, to: usize) -> bool {
    does.iter().any(|d| match *d {
        Does::Refresh { shadow: s, from: a, to: b } => s != shadow && meet((a, b), (from, to)),
        _ => false,
    })
}

/// Whether what flights write of each range [`holder`] is asked about is found
/// in one pass over the writers, for all the ranges a submission's steps read
/// and write at once ([`Writers`]; `VICTORY_CARD_WRITERS_SWEEP=0`: every
/// writer looked at for each range, as before).
///
/// [`holder`] looked at every writer of the flights in the air for each new
/// place read (a few hundred a frame), and anew behind each copy: every
/// range each flight declares its shaders write, by host copy, is one.
/// `planning_bench`, runs each way in turns, medians per frame of what holds
/// the steps' bytes: 208 us against 242 with 512 writers, 334 against 497
/// with 1,500, 759 against 1,170 with 4,096. (Writers sorted for each
/// submission instead, to be found by place, cost more than they saved with
/// 512.)
fn writers_sweep() -> bool {
    crate::toggled!("VICTORY_CARD_WRITERS_SWEEP")
}

/// Why [`holder`] refuses for a writer.
const READ_BACK: &str = "a read-back or a value behind a flight is written there";
const TWO_COPIES: &str = "flights write it through two host copies";

/// What the writers that meet a range, taken in their order, say of where its
/// bytes are on the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Said {
    /// None meets it.
    Nothing,
    /// All write it through the host copy of this one (its place).
    Through(usize),
    /// Why not.
    Refused(&'static str),
}

impl Said {
    /// And writer `i` of `all`, which meets it.
    fn and(self, all: &[Writer], i: usize) -> Said {
        match (self, &all[i].shadow) {
            (Said::Refused(_), _) => self,
            (_, None) => Said::Refused(READ_BACK),
            (Said::Through(j), Some(s)) if all[j].shadow.as_ref().is_none_or(|f| !Arc::ptr_eq(s, f)) => Said::Refused(TWO_COPIES),
            (Said::Through(_), Some(_)) => self,
            (Said::Nothing, Some(_)) => Said::Through(i),
        }
    }
}

/// What flights in the air write, as [`holder`] looks for it: in their order,
/// and what the first `swept` of them say of each range `asked` (sorted),
/// found in one pass over them. Of writers added later (the destinations of
/// copies done here) and of ranges not asked for at first, each writer is
/// looked at.
struct Writers {
    all: Vec<Writer>,
    swept: usize,
    asked: Vec<((usize, usize), Said)>,
}

impl Writers {
    /// `asked`: the ranges that will be asked about; with `sweep` off, none.
    fn new(all: Vec<Writer>, asked: impl IntoIterator<Item = (usize, usize)>, sweep: bool) -> Self {
        if !sweep {
            return Writers { all, swept: 0, asked: Vec::new() };
        }
        // (Each once before they are sorted: some ten fills read each.)
        let mut seen: std::collections::HashSet<(usize, usize), std::hash::BuildHasherDefault<AddressHash>> = Default::default();
        let mut ranges: Vec<(usize, usize)> = asked.into_iter().filter(|r| r.0 < r.1 && seen.insert(*r)).collect();
        ranges.sort_unstable();
        let longest = ranges.iter().map(|r| r.1 - r.0).max().unwrap_or(0);
        let mut asked: Vec<((usize, usize), Said)> = ranges.into_iter().map(|r| (r, Said::Nothing)).collect();
        for (i, w) in all.iter().enumerate() {
            // Those that begin before it ends and no further back than the
            // longest of them from where it begins.
            let first = asked.partition_point(|(r, _)| r.0.saturating_add(longest) <= w.from);
            let last = asked.partition_point(|(r, _)| r.0 < w.to);
            for (r, said) in asked.iter_mut().take(last).skip(first) {
                if meet(*r, (w.from, w.to)) {
                    *said = said.and(&all, i);
                }
            }
        }
        Writers { swept: all.len(), all, asked }
    }

    fn push(&mut self, writer: Writer) {
        self.all.push(writer);
    }

    /// What the writers that meet `[from, to)` say of it.
    fn said(&self, from: usize, to: usize) -> Said {
        let (mut said, next) = match self.asked.binary_search_by_key(&(from, to), |a| a.0) {
            Ok(k) => (self.asked[k].1, self.swept),
            Err(_) => (Said::Nothing, 0),
        };
        for i in next..self.all.len() {
            if meet((self.all[i].from, self.all[i].to), (from, to)) {
                said = said.and(&self.all, i);
            }
        }
        said
    }
}

/// The host copy that holds `[from, to)` on the card once what `writers`
/// write is there: the one they all write it through, or without any the
/// one shaders would be given.
fn holder(writers: &Writers, from: usize, to: usize) -> Result<Arc<Shadow>, &'static str> {
    let shadow = match writers.said(from, to) {
        Said::Refused(why) => return Err(why),
        Said::Through(i) => writers.all[i].shadow.clone().ok_or(READ_BACK)?,
        Said::Nothing => crate::shadow::find(from as u64, (to - from) as u64).ok_or("no host copy of it")?,
    };
    let (start, len) = shadow.span();
    if shadow.in_place() || (from as u64) < start || to as u64 > start + len {
        return Err("no host copy holds all of it");
    }
    Ok(shadow)
}

/// What the steps of `runs` do, and which step each is (its list by address,
/// its place in it). `written`: what flights may write.
fn does_of(written: &[(usize, usize)], runs: &[&HostList]) -> (Vec<Does>, Vec<(usize, usize)>) {
    let mut does = Vec::new();
    // Which step each is. One list's lock at a time: a submission may
    // name a list twice.
    let mut steps = Vec::new();
    for list in runs {
        for (i, step) in list.deferred().copies.iter().enumerate() {
            does.push(match step {
                &Step::Copy(dst, src, len) => Does::Copy {
                    dst,
                    src,
                    len,
                    asked: copy_blocked(written, dst, src, len).is_some(),
                },
                Step::Fill(_, src, len, to) => Does::Fill {
                    src: *src,
                    len: *len,
                    asked: read_blocked(written, *src, *len),
                    to: to.is_some(),
                },
                Step::Texture(staging) => {
                    let (at, len) = staging.memory();
                    Does::Read {
                        from: at,
                        to: at + len,
                        asked: touches(written, at, at + len),
                    }
                }
                &Step::Plane((at, len), _) => Does::Read {
                    from: at,
                    to: at.saturating_add(len),
                    asked: touches(written, at, at.saturating_add(len)),
                },
                &Step::Host(_, (from, to)) if from < to => Does::Read { from, to, asked: false },
                Step::Refresh(shadow, at, len) => Does::Refresh {
                    shadow: Arc::as_ptr(shadow) as usize,
                    from: *at,
                    to: *at + *len,
                },
                Step::Run(_) => Does::Run,
                Step::Placed(p) => Does::Placed { dst: p.dst, src: p.src, len: p.len },
                Step::GpuWrite(..) | Step::Host(..) => continue,
            });
            steps.push((std::ptr::from_ref::<HostList>(list) as usize, i));
        }
    }
    (does, steps)
}

/// With flights in the air: before which of `runs` the submission is cut so
/// that what reads or writes the bytes of a copy at its place in an earlier
/// list ([`BEHIND_PLACED`]) is done on the card in front of a submission of
/// its own, behind that copy.
pub(super) fn cut_for(runs: &[&HostList]) -> Option<usize> {
    if stage() == 0 || !relay_exact() || !(placed_order() || placed_fills()) || runs.len() < 2 {
        return None;
    }
    // (Most submissions have none.)
    let first = runs.iter().position(|l| l.deferred().copies.iter().any(|s| matches!(s, Step::Placed(_))))?;
    if first + 1 == runs.len() {
        return None;
    }
    let written = line().written.clone();
    blocked_by(&written, runs, false)?;
    let (does, steps) = does_of(&written, runs);
    let mut behind = None;
    if plan_with(&does, stage(), true, placed_fills(), &mut behind, &mut Vec::new()) != Err(BEHIND_PLACED) {
        return None;
    }
    let (placed, reader) = behind?;
    let place = |i: usize| runs.iter().position(|l| std::ptr::from_ref::<HostList>(l) as usize == steps[i].0);
    let cut = place(placed)? + 1;
    (place(reader)? >= cut).then_some(cut)
}

/// Whether every page of `[from, to)` can be read (through the kernel:
/// asking Windows walks the page tables, milliseconds in the title's heap).
/// `known`: pages that could be, of the same submission: its fills' places
/// lie eight to a page, and each was read whole to find out.
fn mapped(from: usize, to: usize, known: &mut HashMap<usize, ()>) -> bool {
    const PAGE: usize = 4096;
    (from / PAGE..to.div_ceil(PAGE)).all(|page| {
        known.contains_key(&page) || {
            let there = read_into((page * PAGE).max(from) as *const u8, &mut [0]);
            if there {
                known.insert(page, ());
            }
            there
        }
    })
}

/// A table by addresses and numbers of ours.
type HashMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<AddressHash>>;

/// Where the bytes of the fill that is `step` (its list by address, its place
/// in it) go.
fn fill_to(runs: &[&HostList], step: (usize, usize)) -> Option<FillTo> {
    let list = runs.iter().find(|l| std::ptr::from_ref::<HostList>(l) as usize == step.0)?;
    match list.deferred().copies.get(step.1)? {
        Step::Fill(_, _, _, to) => to.clone(),
        _ => None,
    }
}

/// A fill's slot made to show a copy at its place's bytes ([`placed_fills`]):
/// the slot (title heap, slot), the host copy the copy writes, and the card
/// address and bytes of the fill's part of it.
struct Shown {
    heap: usize,
    index: u32,
    shadow: Arc<Shadow>,
    gpu: u64,
    len: u32,
}

/// Since the last frame-rate line: fills shown a copy at its place's bytes.
static SERVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// For [`Host::take_steps`]: where each fill of `served` (fill, copy at its
/// place, by place in `does` and `steps`) is shown its bytes. Refused unless
/// every one can be: the fill has a slot of its own (not a buffer, which
/// our list would have to fill at the copy's place); flights in the air do
/// not hold the copy up (it would take a source on the CPU they may write:
/// [`place::Placed::waits`]); the card address is one a constant buffer view
/// may start at, and the view's bytes lie in the host copy's buffer.
fn show_placed(
    written: &[(usize, usize)],
    runs: &[&HostList],
    does: &[Does],
    steps: &[(usize, usize)],
    served: &[(usize, usize)],
) -> Result<Vec<Shown>, &'static str> {
    // A constant buffer view starts at a multiple of 256 bytes and covers a
    // multiple of 256 bytes (`descriptor/host.rs` `constant_bytes`).
    const ALIGN: u64 = 256;
    let mut shown = Vec::with_capacity(served.len());
    for &(i, p) in served {
        let Does::Fill { src, len, .. } = does[i] else {
            continue;
        };
        let slot = match fill_to(runs, steps[i]) {
            Some(FillTo::Slot(heap, index)) => Some((heap, index)),
            _ => None,
        };
        let placed = runs.iter().find(|l| std::ptr::from_ref::<HostList>(l) as usize == steps[p].0).and_then(|list| {
            match list.deferred().copies.get(steps[p].1) {
                Some(Step::Placed(placed)) => Some((placed.shadow.clone(), matches!(placed.waits(written), place::Waits::Yes))),
                _ => None,
            }
        });
        let view = (len as u64).min(64 << 10).next_multiple_of(ALIGN);
        match (slot, placed) {
            (Some((heap, index)), Some((shadow, false)))
                if !shadow.in_place()
                    && shadow.gpu(src as u64).is_multiple_of(ALIGN)
                    && shadow.offset(src as u64) + view <= shadow.width() =>
            {
                let gpu = shadow.gpu(src as u64);
                shown.push(Shown { heap, index, shadow, gpu, len: len as u32 });
            }
            _ => return Err("a fill behind a copy at its place cannot be shown that copy's bytes"),
        }
    }
    Ok(shown)
}

/// A step done on the card.
struct Op {
    from: (Arc<Shadow>, usize),
    len: usize,
    /// Its place in the buffer between.
    at: u64,
    level: u32,
    to: To,
}

enum To {
    /// A host copy, and the title address.
    Copy(Arc<Shadow>, usize),
    /// A descriptor slot (title heap, slot).
    Slot(usize, u32),
    /// A buffer's beginning.
    Buffer(ID3D12Resource),
}

/// Records a level of what [`stage`] describes into `list` (open): `reads`
/// are copied into `between` (source, offset in it, offset in `between`,
/// bytes), then `writes` out of it (destination, offset in it, offset in
/// `between`, bytes). `between` is left readable as constants (and must be
/// so, unless this is the `first` level), the others in the common state,
/// as the submission's lists expect them.
fn record(
    first: bool,
    list: &ID3D12GraphicsCommandList,
    between: &ID3D12Resource,
    reads: &[(&ID3D12Resource, u64, u64, u64)],
    writes: &[(&ID3D12Resource, u64, u64, u64)],
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let (source, dest) = (D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
    let mut sources: Vec<&ID3D12Resource> = Vec::new();
    let mut dests: Vec<&ID3D12Resource> = Vec::new();
    for (all, list) in [(reads, &mut sources), (writes, &mut dests)] {
        for &(buffer, ..) in all {
            if !list.iter().any(|b| b.as_raw() == buffer.as_raw()) {
                list.push(buffer);
            }
        }
    }
    let both = |b: &ID3D12Resource| dests.iter().any(|d| d.as_raw() == b.as_raw());
    let constants = source | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    let mut barriers = vec![transition(between, dest, constants)];
    barriers.extend(sources.iter().map(|b| transition(b, source, if both(b) { dest } else { common })));
    let done: Vec<D3D12_RESOURCE_BARRIER> = dests.iter().map(|b| transition(b, dest, common)).collect();
    // SAFETY: an open list; live buffers, and the callers' ranges lie in
    // them. The buffers start in the common state (the list is the first of
    // its call) and are promoted by their first use.
    unsafe {
        if first {
            // What earlier lists' shaders wrote, first.
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: std::mem::ManuallyDrop::new(None),
                    }),
                },
            }]);
        } else {
            list.ResourceBarrier(&[transition(between, constants, dest)]);
        }
        for &(buffer, offset, at, len) in reads {
            list.CopyBufferRegion(between, at, buffer, offset, len);
        }
        list.ResourceBarrier(&barriers);
        for &(buffer, offset, at, len) in writes {
            list.CopyBufferRegion(buffer, offset, between, at, len);
        }
        if !done.is_empty() {
            list.ResourceBarrier(&done);
        }
    }
}

/// The list in front of a submission's, and its buffer ([`BETWEEN`] bytes).
struct Own {
    list: HostList,
    between: ID3D12Resource,
}

// SAFETY: D3D12 objects are free-threaded, and the list is touched by one
// thread at a time (the submitting one until it is sent, then the one that
// lands it, then nobody until it is taken out of `POOL`).
unsafe impl Send for Own {}

/// Those that have landed: closed, their steps dropped.
static POOL: Mutex<Vec<Own>> = Mutex::new(Vec::new());

/// Since the last frame-rate line: fills and copies done on the card, their
/// bytes, submissions that waited instead, refused by a check, and fills that read where a
/// copy at its place ahead of them takes its bytes from ([`read_behind_placed`]).
static DONE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// What [`Host::card_steps`] took off a submission: the list that does it,
/// for the submission to run first, and the steps the CPU leaves out (their
/// list by address, their place in it).
pub(super) struct Taken {
    own: Own,
    steps: std::collections::HashSet<(usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
    copied: Vec<(Arc<Shadow>, usize, usize)>,
}

impl Taken {
    pub(super) fn list(&self) -> &HostList {
        &self.own.list
    }

    /// Whether step `i` of `list` is done by this.
    pub(super) fn takes(&self, list: &HostList, i: usize) -> bool {
        self.steps.contains(&(std::ptr::from_ref(list) as usize, i))
    }

    fn copied(&self) -> impl Iterator<Item = Writer> {
        self.copied.iter().map(|(shadow, from, to)| Writer {
            shadow: Some(shadow.clone()),
            from: *from,
            to: *to,
            copy: true,
        })
    }

    /// The submission has run and landed: the list and its buffer are free.
    pub(super) fn landed(self) {
        // The host copies its steps held go; its commands stay until the
        // next use resets it.
        drop(std::mem::take(&mut *self.own.list.deferred()));
        POOL.lock().unwrap_or_else(|e| e.into_inner()).push(self.own);
    }
}

/// The steps of `runs` (as [`does_of`] gives them, and which each is), those
/// of them done on the card ([`plan_with`]), and the fills shown a copy at
/// its place's bytes ([`placed_fills`]).
type Chosen = (Vec<Does>, Vec<(usize, usize)>, Vec<(usize, u32)>, Vec<(usize, usize)>);

/// The first part of [`Host::card_steps`]: what `runs` do, and which of their
/// steps are done on the card in `stage`; `None` if none is.
fn choose(written: &[(usize, usize)], runs: &[&HostList], stage: u32) -> Result<Option<Chosen>, &'static str> {
    let (mut does, steps) = does_of(written, runs);
    let serve = placed_fills();
    let by_source = !serve && placed_reads() && read_behind_placed(&mut does, written) > 0;
    if by_source && placed_read_on_cpu(&does, written) {
        return Err(PLACED_READER);
    }
    let mut served = Vec::new();
    let chosen = plan_with(&does, stage, placed_order() || by_source || serve, serve, &mut None, &mut served)?;
    Ok((!chosen.is_empty() || !served.is_empty()).then_some((does, steps, chosen, served)))
}

/// What the card does for the steps chosen, before anything is recorded.
struct Planned {
    ops: Vec<Op>,
    /// The copies into the buffer between: from the host copy, the address,
    /// the bytes, to where in the buffer, on which level.
    reads: Vec<(Arc<Shadow>, usize, usize, u64, u32)>,
    /// The bytes of the buffer between used.
    end: u64,
}

/// Whether places read that lie near one another in the same host copy, on
/// the same level, are brought into the buffer between by one copy, as
/// they lie (`VICTORY_CARD_READS_JOINED=0`: a copy for each, as before).
///
/// Each copy recorded is some 0.3 us of the submitting thread, and the
/// places of the title's ring of constants lie side by side. `planning_bench`,
/// runs each way in turns, medians per frame of the list: 101 us against 231
/// with 300 places a frame, 82 against 1,676 with 3,000.
fn reads_joined() -> bool {
    crate::toggled!("VICTORY_CARD_READS_JOINED")
}

/// Bytes between two places read that are copied with them rather than
/// begin a copy of their own ([`reads_joined`]).
const JOINED_GAP: usize = 4096;

/// Where in the buffer between each of `places` (host copy by address,
/// address, bytes, level) is, and the copies that bring them: the place
/// whose host copy and level it is, the address, the bytes, where they go.
/// `joined`: [`reads_joined`]; without it each place has its own, one behind
/// the other as they come. A place's bytes begin at a multiple of 256 (a
/// constant buffer's start): one joins the copy before only if it lies a
/// multiple of 256 behind that copy's start.
#[allow(clippy::type_complexity)]
fn lay_out(places: &[(usize, usize, usize, u32)], joined: bool) -> Result<(Vec<u64>, Vec<(usize, usize, usize, u64)>, u64), &'static str> {
    let mut order: Vec<usize> = (0..places.len()).collect();
    if joined {
        order.sort_unstable_by_key(|&k| (places[k].0, places[k].3, places[k].1));
    }
    let mut at = vec![0u64; places.len()];
    let mut copies: Vec<(usize, usize, usize, u64)> = Vec::new();
    let mut end = 0u64;
    for k in order {
        let (copy, src, len, level) = places[k];
        if let Some(last) = copies.last_mut()
            && joined
            && (places[last.0].0, places[last.0].3) == (copy, level)
            && src <= last.1 + last.2 + JOINED_GAP
            && (src - last.1) % 256 == 0
        {
            let grown = (src + len).max(last.1 + last.2) - last.1;
            end = last.3 + grown as u64;
            if end > BETWEEN {
                return Err("too much at once");
            }
            last.2 = grown;
            at[k] = last.3 + (src - last.1) as u64;
            continue;
        }
        let start = end.next_multiple_of(256);
        if start + len as u64 > BETWEEN {
            return Err("too much at once");
        }
        copies.push((k, src, len, start));
        at[k] = start;
        end = start + len as u64;
    }
    Ok((at, copies, end.next_multiple_of(256)))
}

/// The second part: for each step `chosen` of `does` (`steps`: which step
/// each is, in `runs`), the host copy that holds what it reads once what
/// `writers` write is there, its place in the buffer between, and where its
/// bytes go.
fn ops_of(
    does: &[Does],
    steps: &[(usize, usize)],
    chosen: &[(usize, u32)],
    writers: Vec<Writer>,
    runs: &[&HostList],
) -> Result<Planned, &'static str> {
    // What is asked of them: what the steps read, and what copies write.
    let asked = chosen.iter().filter_map(|&(i, _)| reads_writes(&does[i])).flat_map(|(r, w)| [r, w]);
    let mut writers = Writers::new(writers, asked, writers_sweep());
    let mut ops: Vec<Op> = Vec::with_capacity(chosen.len());
    let mut places: HashMap<(usize, usize, usize, u32), (u64, Arc<Shadow>)> = HashMap::default();
    // Some 2,800 fills a frame, of a few hundred places: what holds each
    // is looked for once, as long as no copy is added to the writers.
    let mut held: HashMap<(usize, usize), Arc<Shadow>> = HashMap::default();
    let mut room = HashMap::default();
    let mut end = 0u64;
    for &(i, level) in chosen {
        let Some(((src, _), (dst, _))) = reads_writes(&does[i]) else {
            continue;
        };
        let (Does::Copy { len, .. } | Does::Fill { len, .. }) = does[i] else {
            continue;
        };
        if len == 0 {
            return Err("nothing to read");
        }
        let from = match held.get(&(src, len)) {
            Some(from) => from.clone(),
            None => {
                let from = holder(&writers, src, src + len)?;
                held.insert((src, len), from.clone());
                from
            }
        };
        let place = (Arc::as_ptr(&from) as usize, src, len, level);
        let at = match places.get(&place) {
            Some(&(at, _)) => at,
            None => {
                if end + len as u64 > BETWEEN {
                    return Err("too much at once");
                }
                if !mapped(src, src + len, &mut room) {
                    return Err("not all of what it reads is mapped");
                }
                let at = end;
                end = (end + len as u64).next_multiple_of(256);
                places.insert(place, (at, from.clone()));
                at
            }
        };
        let to = match does[i] {
            Does::Copy { .. } => {
                let to = holder(&writers, dst, dst + len)?;
                if elsewhere(does, Arc::as_ptr(&to) as usize, dst, dst + len) {
                    return Err("another host copy of what it writes is read");
                }
                if !mapped(dst, dst + len, &mut room) {
                    return Err("not all of what it writes is mapped");
                }
                // What the steps behind it read of it is in that host
                // copy, or nowhere.
                writers.push(Writer {
                    shadow: Some(to.clone()),
                    from: dst,
                    to: dst + len,
                    copy: true,
                });
                held.clear();
                To::Copy(to, dst)
            }
            _ => match fill_to(runs, steps[i]) {
                Some(FillTo::Slot(heap, index)) => To::Slot(heap, index),
                Some(FillTo::Buffer(buffer)) => To::Buffer(buffer),
                None => continue,
            },
        };
        ops.push(Op {
            from: (from, src),
            len,
            at,
            level,
            to,
        });
    }
    // The places as they came, and where they go.
    let mut places: Vec<((usize, usize, usize, u32), (u64, Arc<Shadow>))> = places.into_iter().collect();
    places.sort_unstable_by_key(|(_, (at, _))| *at);
    let keys: Vec<(usize, usize, usize, u32)> = places.iter().map(|(key, _)| *key).collect();
    // (What is copied with them between places may not fit where they
    // would one by one: then one by one.)
    let (at, copies, end) = match lay_out(&keys, reads_joined()) {
        Err(_) if reads_joined() => lay_out(&keys, false)?,
        laid => laid?,
    };
    // (Each op's place was where it came; `at` says where it goes.)
    let came: HashMap<u64, u64> = places.iter().zip(&at).map(|((_, (was, _)), &now)| (*was, now)).collect();
    for op in &mut ops {
        op.at = came[&op.at];
    }
    let reads = copies.into_iter().map(|(k, src, len, at)| (places[k].1.1.clone(), src, len, at, places[k].0.3)).collect();
    Ok(Planned { ops, reads, end })
}

/// The third part: records `planned` into `own`'s list, and closes it.
/// Returns the destinations of its copies (host copy, from, to).
#[allow(clippy::type_complexity)]
fn record_ops(own: &Own, ops: &[Op], reads: &[(Arc<Shadow>, usize, usize, u64, u32)], end: u64) -> Vec<(Arc<Shadow>, usize, usize)> {
    // First every refresh, then the writes: the bytes compared with are
    // the title's. (One step for each host copy, over all that is read of
    // it: a flush brings a copy up to date from the first range asked for
    // to the last, whatever the steps.)
    let mut spans: ByCopy<(Arc<Shadow>, usize, usize)> = ByCopy::default();
    for op in ops {
        let to = match &op.to {
            To::Copy(to, dst) => Some((to, *dst)),
            _ => None,
        };
        for (shadow, at) in std::iter::once((&op.from.0, op.from.1)).chain(to) {
            let span = spans.entry(Arc::as_ptr(shadow) as usize).or_insert_with(|| (shadow.clone(), at, at + op.len));
            (span.1, span.2) = (span.1.min(at), span.2.max(at + op.len));
        }
    }
    for (shadow, from, to) in spans.into_values() {
        shadow.refresh(&own.list, from as u64, (to - from) as u64);
    }
    let mut copied = Vec::new();
    for op in ops {
        if let To::Copy(to, dst) = &op.to {
            to.gpu_writes(&own.list, *dst as u64, op.len as u64);
            copied.push((to.clone(), *dst, *dst + op.len));
        }
    }
    #[cfg(feature = "diagnostics")]
    own.list.note_op(|| format!("{} copies of title memory done on the card, {end} bytes (VICTORY_CARD_STEPS)", ops.len()));
    let _ = end;
    // (No level when every taken fill is shown a copy at its place: our
    // list then goes to the card empty.)
    let levels = if ops.is_empty() { 0 } else { ops.iter().map(|op| op.level).max().unwrap_or(0) + 1 };
    for level in 0..levels {
        let reads: Vec<(&ID3D12Resource, u64, u64, u64)> = reads
            .iter()
            .filter(|r| r.4 == level)
            .map(|(from, src, len, at, _)| (&from.buffer, from.offset(*src as u64), *at, *len as u64))
            .collect();
        let mut writes = Vec::new();
        for op in ops.iter().filter(|op| op.level == level) {
            let len = op.len as u64;
            match &op.to {
                To::Copy(to, dst) => writes.push((&to.buffer, to.offset(*dst as u64), op.at, len)),
                To::Buffer(buffer) => writes.push((buffer, 0, op.at, len)),
                To::Slot(..) => {}
            }
        }
        record(level == 0, &own.list.list, &own.between, &reads, &writes);
    }
    own.list.close();
    copied
}

/// Makes a descriptor slot a constant buffer view: (title heap, slot, buffer,
/// its GPU address, bytes), as [`crate::descriptor::constant_slot`] does.
type SetSlot<'a> = dyn Fn(usize, u32, &ID3D12Resource, u64, u32) + Sync + 'a;

/// Whether the fills' slots are made on the submitting thread alone
/// (`VICTORY_CARD_SLOTS_ONE_THREAD=0`: on eight parts spread over the threads
/// of `crate::land::each_under`, as before).
///
/// Each slot the card's steps point lets go of what it showed before, one of
/// our other buffers between in the air most often: into the one queue of
/// what is let go (`crate::host::retire_resource`), under its lock, and the
/// buffer it shows now is held (one count of one object for all of them).
/// On six threads they stood in line for both: in `planning_bench` (3,200
/// fills a frame, four of our lists in the air; eight runs each way, in
/// turns), with other builds running on the machine, the slots took 1,200 us
/// a frame on eight parts against 545 on one thread, and the other parts were
/// slower beside them too: the whole planning 2.09 ms a frame against 1.03.
/// With the machine quieter the two were even (1.13 ms against 1.16, ten
/// runs each way): the threads help only when they are not waited for.
fn slots_one_thread() -> bool {
    crate::toggled!("VICTORY_CARD_SLOTS_ONE_THREAD")
}

/// The last part: the fills' slots are pointed at their bytes in `between`.
fn point_slots(ops: &[Op], between: &ID3D12Resource, set: &SetSlot<'_>) {
    // SAFETY: a live buffer.
    let gpu = unsafe { between.GetGPUVirtualAddress() };
    // (11,000 slots a frame in a street, two descriptors each: with
    // `slots_one_thread` off on several threads, a slot always on the same
    // one, in the steps' order.)
    let parts = if ops.len() < 256 || slots_one_thread() { 1 } else { 8 };
    crate::land::each_under(parts, &|part| {
        for op in ops {
            if let To::Slot(heap, index) = &op.to
                && *index as usize / 4 % parts == part
            {
                // (A heap that is gone: nothing can read the slot.)
                set(*heap, *index, between, gpu + op.at, op.len as u32);
            }
        }
    });
}

impl Host {
    /// With flights in the air: if what keeps `runs` from being prepared
    /// now is reads of title memory that can all be done on the card
    /// ([`stage`]), the list that does them. `None` if nothing is in the
    /// way or the old wait is due. Under the submission lock.
    pub(super) fn card_steps(&self, runs: &[&HostList]) -> Option<Taken> {
        if stage() == 0 || !relay_exact() {
            return None;
        }
        let (written, copies) = {
            let line = line();
            if line.written.is_empty() {
                return None;
            }
            (line.written.clone(), copies(&line))
        };
        blocked_by(&written, runs, false)?;
        let taken = if copied_read(&copies, runs) {
            Err("a copy done on the card is read through another host copy")
        } else {
            self.take_steps(&written, runs)
        };
        match taken {
            Ok(taken) => taken,
            Err(why) => {
                DONE[3].fetch_add(1, Ordering::Relaxed);
                count_refusal(why);
                #[cfg(feature = "diagnostics")]
                refused(why);
                let _ = why;
                None
            }
        }
    }

    fn take_steps(&self, written: &[(usize, usize)], runs: &[&HostList]) -> Result<Option<Taken>, &'static str> {
        let mut spent = crate::timeline::span("steps on the card: chosen");
        let Some((does, steps, chosen, served)) = choose(written, runs, stage())? else {
            return Ok(None);
        };
        // The fills given a copy at its place's bytes: the slot, and where in
        // that copy's host copy on the card they are. Checked before anything
        // is recorded or written.
        let shown = show_placed(written, runs, &does, &steps, &served)?;
        spent.next("steps on the card: what holds their bytes");
        let writers = {
            let line = line();
            let mut all = writers(&line.line);
            all.extend(line.landing.iter().map(|w| Writer {
                shadow: w.shadow.clone(),
                ..*w
            }));
            all
        };
        let planned = ops_of(&does, &steps, &chosen, writers, runs)?;
        spent.next("steps on the card: the list");
        let Some(own) = self.own_list() else {
            return Err("no host list or buffer for it");
        };
        let Planned { ops, reads, end } = planned;
        let copied = record_ops(&own, &ops, &reads, end);
        spent.next("steps on the card: the slots");
        point_slots(&ops, &own.between, &crate::descriptor::constant_slot);
        for s in &shown {
            crate::descriptor::constant_slot(s.heap, s.index, &s.shadow.buffer, s.gpu, s.len);
        }
        let copies = ops.iter().filter(|op| matches!(op.to, To::Copy(..))).count();
        DONE[0].fetch_add((ops.len() - copies) as u64, Ordering::Relaxed);
        DONE[1].fetch_add(copies as u64, Ordering::Relaxed);
        DONE[2].fetch_add(ops.iter().map(|op| op.len as u64).sum(), Ordering::Relaxed);
        SERVED.fetch_add(shown.len() as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        noted(&ops);
        spent.end();
        Ok(Some(Taken {
            own,
            steps: chosen.iter().map(|&(i, _)| steps[i]).chain(served.iter().map(|&(i, _)| steps[i])).collect(),
            copied,
        }))
    }

    /// A list of ours open for recording, and its buffer.
    fn own_list(&self) -> Option<Own> {
        let pooled = POOL.lock().unwrap_or_else(|e| e.into_inner()).pop();
        if let Some(own) = pooled {
            own.list.reset();
            return Some(own);
        }
        let between = self.uav_buffer(BETWEEN)?;
        name(&between, || "copies of title memory on the card".into());
        let list = self.new_list().ok()?;
        Some(Own { list, between })
    }
}

/// Diagnostics: the copies and fills done on the card since the last
/// frame-rate line, by bytes, host copy read and host copy written (start
/// and length; zeros for a fill): how many, and the last title addresses.
#[cfg(feature = "diagnostics")]
type Noted = std::collections::HashMap<(usize, (u64, u64), (u64, u64)), (u64, usize, usize)>;
#[cfg(feature = "diagnostics")]
static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

#[cfg(feature = "diagnostics")]
fn noted(ops: &[Op]) {
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Default::default);
    for op in ops {
        let (to, dst) = match &op.to {
            To::Copy(to, dst) => (to.span(), *dst),
            To::Slot(..) | To::Buffer(_) => ((0, 0), 0),
        };
        let e = noted.entry((op.len, op.from.0.span(), to)).or_default();
        *e = (e.0 + 1, op.from.1, dst);
    }
}

/// Why submissions were refused since the last line, and how often (few a frame: a list is enough).
static REFUSALS: std::sync::Mutex<Vec<(&'static str, u32)>> = std::sync::Mutex::new(Vec::new());

fn count_refusal(why: &'static str) {
    let mut all = REFUSALS.lock().unwrap_or_else(|e| e.into_inner());
    match all.iter_mut().find(|(w, _)| std::ptr::eq(*w, why)) {
        Some((_, n)) => *n += 1,
        None => all.push((why, 1)),
    }
}

/// For the frame-rate line.
pub(super) fn log(frames: f64) {
    if stage() == 0 {
        return;
    }
    let refusals = std::mem::take(&mut *REFUSALS.lock().unwrap_or_else(|e| e.into_inner()));
    if !refusals.is_empty() {
        let all: Vec<String> = refusals.iter().map(|(why, n)| format!("{:.2} {why}", f64::from(*n) / frames)).collect();
        tracing::info!("submissions refused for the card's steps, per frame: {}", all.join("; "));
    }
    let d: Vec<f64> = DONE.iter().map(|d| d.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "steps done on the card instead of waiting for flights, per frame (VICTORY_CARD_STEPS={}): {:.2} fills, {:.2} buffer \
         copies, {:.1} KB; {:.2} submissions refused and waited; {:.2} fills read where a copy at its place takes its bytes \n         from (VICTORY_PLACED_READS)",
        stage(),
        d[0],
        d[1],
        d[2] / 1024.0,
        d[3],
        d[4],
    );
    let served = SERVED.swap(0, Ordering::Relaxed) as f64 / frames;
    if placed_fills() {
        tracing::info!(
            "fills behind a copy at its place shown that copy's bytes on the card, per frame (VICTORY_PLACED_FILLS=1): {served:.2}"
        );
    }
    #[cfg(feature = "diagnostics")]
    {
        let noted = NOTED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut noted: Vec<_> = noted.into_iter().collect();
        noted.sort_unstable_by_key(|(_, e)| std::cmp::Reverse(e.0));
        for ((len, from, to), (n, src, dst)) in noted.into_iter().take(5) {
            let n = n as f64 / frames;
            if to.1 == 0 {
                tracing::info!("done on the card, per frame: {n:.2} fills of {len:#x} bytes from the host copy of {:#x}+{:#x} (last {src:#x})", from.0, from.1);
            } else {
                tracing::info!(
                    "done on the card, per frame: {n:.2} copies of {len:#x} bytes from the host copy of {:#x}+{:#x} (last {src:#x}) \
                     to that of {:#x}+{:#x} (last {dst:#x})",
                    from.0,
                    from.1,
                    to.0,
                    to.1
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(dst: usize, src: usize, len: usize, asked: bool) -> Does {
        Does::Copy { dst, src, len, asked }
    }

    fn fill(src: usize, len: usize, asked: bool) -> Does {
        Does::Fill { src, len, asked, to: true }
    }

    fn stuck(src: usize, len: usize) -> Does {
        Does::Fill { src, len, asked: false, to: false }
    }

    /// [`plan_with`] without fills served by copies at their place.
    fn plan(does: &[Does], stage: u32, by_order: bool, behind: &mut Option<(usize, usize)>) -> Result<Vec<(usize, u32)>, &'static str> {
        plan_with(does, stage, by_order, false, behind, &mut Vec::new())
    }

    /// What is done on the card, as (place, level), in stage 2.
    fn planned(does: &[Does]) -> Vec<(usize, u32)> {
        plan(does, 2, true, &mut None).unwrap()
    }

    /// Only what is asked for is taken, all of it, and a step that stands
    /// in none of their ways stays where it is.
    #[test]
    fn steps_apart_from_one_another_are_taken() {
        let does = [
            copy(1000, 5000, 100, false),
            fill(2000, 64, true),
            Does::Refresh { shadow: 1, from: 0, to: 9000 },
            copy(3000, 6000, 100, true),
            fill(1000, 64, false),
            Does::Read { from: 3100, to: 4000, asked: false },
            stuck(3100, 5),
        ];
        assert_eq!(planned(&does), [(1, 0), (3, 0)]);
        // Two fills of the same bytes.
        assert_eq!(plan(&[fill(0, 64, true), fill(32, 64, true)], 1, true, &mut None), Ok(vec![(0, 0), (1, 0)]));
        assert_eq!(plan(&[fill(0, 64, false)], 1, true, &mut None), Ok(vec![]));
        // Ends that touch are apart.
        let does = [
            copy(1000, 5000, 100, true),
            copy(900, 9000, 100, false),
            copy(1100, 9000, 5, false),
            copy(4900, 9000, 100, false),
        ];
        assert_eq!(planned(&does), [(0, 0)]);
    }

    /// What depends on a taken step, or it on it, is taken too, on the level
    /// the order of the steps asks for.
    #[test]
    fn steps_that_depend_on_one_another_are_taken_in_order() {
        let taken = copy(1000, 5000, 100, true);
        // Reads what it writes, behind and ahead of it.
        assert_eq!(planned(&[taken, fill(1099, 64, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[fill(1099, 64, false), taken]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(7000, 1050, 10, false)]), [(0, 0), (1, 1)]);
        // Writes what it reads, and what it writes.
        assert_eq!(planned(&[copy(5099, 9000, 1, false), taken]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(5099, 9000, 1, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(999, 9000, 2, false)]), [(0, 0), (1, 1)]);
        // The same list twice.
        assert_eq!(planned(&[taken, taken]), [(0, 0), (1, 1)]);
        // A chain, with steps apart from it in between, and two fills of one
        // copy on one level.
        let does = [
            copy(8000, 7000, 50, false),
            taken,
            copy(2000, 1010, 20, false),
            fill(90_000, 10, false),
            fill(2000, 20, false),
            fill(2010, 20, true),
            copy(1000, 2005, 5, false),
            fill(1000, 100, false),
        ];
        assert_eq!(planned(&does), [(1, 0), (2, 1), (4, 2), (5, 2), (6, 2), (7, 3)]);
        // A fill is in nobody's way.
        assert_eq!(planned(&[taken, fill(5000, 100, false)]), [(0, 0)]);
        // A copy ahead that a taken one only shares its source with.
        assert_eq!(planned(&[copy(7000, 5000, 10, false), taken]), [(1, 0)]);
    }

    /// A copy at its place in a list is in the way of what reads or writes its
    /// bytes behind it, not of what did ahead of it.
    #[test]
    fn copies_at_their_place_stand_in_the_way_of_what_is_behind_them() {
        let placed = Does::Placed { dst: 2000, src: 3000, len: 64 };
        let behind = |does: &[Does]| {
            let mut found = None;
            let refused = plan(does, 2, true, &mut found);
            assert!(refused.is_ok() || found.is_some() && refused == Err(BEHIND_PLACED));
            assert_eq!(plan(does, 2, false, &mut None).is_err(), does.len() > 1 && !matches!(does, [_, Does::Fill { src: 5000, .. }]));
            found
        };
        assert_eq!(behind(&[fill(2032, 64, true), placed]), None);
        assert_eq!(behind(&[placed, fill(2032, 64, true)]), Some((0, 1)));
        assert_eq!(behind(&[placed, fill(5000, 64, true)]), None);
        assert_eq!(behind(&[fill(2000, 8, true), placed, fill(2000, 8, true)]), Some((1, 2)));
        // One that writes what it copies from, and one that writes over it.
        assert_eq!(behind(&[copy(3000, 5000, 8, true), placed]), None);
        assert_eq!(behind(&[placed, copy(3000, 5000, 8, true)]), Some((0, 1)));
        assert_eq!(behind(&[copy(2060, 5000, 8, true), placed]), None);
        assert_eq!(behind(&[placed, copy(2060, 5000, 8, true)]), Some((0, 1)));
    }

    /// With `VICTORY_PLACED_FILLS`: (what is done in front, fills served by a
    /// copy at its place), or why not.
    fn serving(does: &[Does]) -> Result<(Vec<(usize, u32)>, Vec<(usize, usize)>), &'static str> {
        let mut served = Vec::new();
        plan_with(does, 2, true, true, &mut None, &mut served).map(|chosen| (chosen, served))
    }

    /// A fill behind a copy at its place that reads only what the copy writes
    /// is given the copy's bytes and stands in nobody's way; anything else
    /// behind the copy that touches its bytes refuses as before.
    #[test]
    fn fills_behind_a_copy_at_its_place_are_shown_its_bytes() {
        let placed = Does::Placed { dst: 2000, src: 3000, len: 64 };
        // Inside it, at its ends, and twice.
        assert_eq!(serving(&[placed, fill(2032, 32, true)]), Ok((vec![], vec![(1, 0)])));
        assert_eq!(serving(&[placed, fill(2000, 64, true), fill(2000, 8, true)]), Ok((vec![], vec![(1, 0), (2, 0)])));
        // Beside it, the others are still done in front; ahead of it, it
        // reads what was there before.
        assert_eq!(serving(&[placed, fill(2000, 8, true), fill(5000, 8, true)]), Ok((vec![(2, 0)], vec![(1, 0)])));
        assert_eq!(serving(&[fill(2000, 8, true), placed]), Ok((vec![(0, 0)], vec![])));
        // Without the switch, refused as before.
        assert_eq!(plan(&[placed, fill(2032, 32, true)], 2, true, &mut None), Err(BEHIND_PLACED));
        // Past its end: part of it is not the copy's.
        assert_eq!(serving(&[placed, fill(2032, 64, true)]), Err(BEHIND_PLACED));
        // A later copy at its place over part of it decides, and does not
        // hold all of it.
        let over = Does::Placed { dst: 2040, src: 4000, len: 8 };
        assert_eq!(serving(&[placed, over, fill(2000, 64, true)]), Err(BEHIND_PLACED));
        assert_eq!(serving(&[placed, over, fill(2040, 8, true)]), Ok((vec![], vec![(2, 1)])));
        // Something behind it reads its bytes on the CPU: title memory, where
        // they are only once the flights have landed.
        assert_eq!(serving(&[placed, fill(2000, 8, true), Does::Read { from: 2010, to: 2012, asked: false }]), Err(BEHIND_PLACED));
        assert_eq!(serving(&[placed, fill(2000, 8, true), fill(2050, 4, false)]), Err(BEHIND_PLACED));
        assert_eq!(serving(&[placed, fill(2000, 8, true), Does::Placed { dst: 6000, src: 2010, len: 8 }]), Err(BEHIND_PLACED));
        // A copy behind it in its way still refuses.
        assert_eq!(serving(&[placed, fill(2000, 8, true), copy(2000, 5000, 8, true)]), Err(BEHIND_PLACED));
    }

    /// Whatever the steps, done level by level (in a level every read
    /// before every write) they read and leave what they read and leave one
    /// after the other, the CPU's steps ahead of all of them.
    #[test]
    fn levels_do_what_the_order_does() {
        let mut seed = 12345u32;
        let mut random = move |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % n
        };
        let (mut done, mut refused) = (0, 0);
        for _ in 0..4000 {
            let does: Vec<Does> = (0..2 + random(9))
                .map(|_| {
                    let (at, other, len) = (random(60) as usize, random(60) as usize, 1 + random(8) as usize);
                    let asked = random(4) == 0;
                    match random(8) {
                        0..4 => copy(at, other, len, asked),
                        4..6 => fill(at, len, asked),
                        6 => stuck(at, len),
                        _ => Does::Read { from: at, to: at + len, asked: false },
                    }
                })
                .collect();
            let Ok(chosen) = plan(&does, 2, true, &mut None) else {
                refused += 1;
                continue;
            };
            done += 1;
            let start: Vec<u32> = (0..80).collect();
            // One after the other: what each reads, and what is left.
            let mut memory = start.clone();
            let mut wanted = Vec::new();
            for d in &does {
                let (from, to) = match *d {
                    Does::Read { from, to, .. } => (from, to),
                    _ => reads_writes(d).unwrap().0,
                };
                wanted.push(memory[from..to].to_vec());
                if let Does::Copy { dst, src, len, .. } = *d {
                    memory.copy_within(src..src + len, dst);
                }
            }
            // The CPU's, then the card's.
            let mut cpu = start.clone();
            let taken = |i: usize| chosen.iter().any(|c| c.0 == i);
            for (i, d) in does.iter().enumerate().filter(|&(i, _)| !taken(i)) {
                let (from, to) = match *d {
                    Does::Read { from, to, .. } => (from, to),
                    _ => reads_writes(d).unwrap().0,
                };
                assert_eq!(cpu[from..to], wanted[i][..], "step {i} of {does:?}");
                if let Does::Copy { dst, src, len, .. } = *d {
                    cpu.copy_within(src..src + len, dst);
                }
            }
            let mut card = cpu.clone();
            for level in 0..=chosen.iter().map(|c| c.1).max().unwrap_or(0) {
                let of: Vec<usize> = chosen.iter().filter(|c| c.1 == level).map(|c| c.0).collect();
                let before = card.clone();
                for i in of {
                    let ((from, to), (dst, _)) = reads_writes(&does[i]).unwrap();
                    assert_eq!(before[from..to], wanted[i][..], "step {i} of {does:?}: {chosen:?}");
                    if matches!(does[i], Does::Copy { .. }) {
                        card[dst..dst + to - from].copy_from_slice(&before[from..to]);
                    }
                }
            }
            assert_eq!(card, memory, "{does:?}: {chosen:?}");
        }
        assert!(done > 500 && refused > 100, "{done} {refused}");
    }

    /// What cannot be done on the card refuses the lot, where it stands in
    /// the way.
    #[test]
    fn a_fill_behind_a_copy_at_its_place_reads_where_the_copy_does() {
        let fill = |src| Does::Fill { src, len: 0x100, asked: true, to: true };
        let mut does = vec![
            fill(0x1000),
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            fill(0x1080),
            fill(0x1180),
        ];
        // Ahead of the copy: as it was. Behind it and inside: from the source. Partly outside: as it was.
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 1);
        assert!(matches!(does[0], Does::Fill { src: 0x1000, .. }));
        assert!(matches!(does[2], Does::Fill { src: 0x9080, .. }));
        assert!(matches!(does[3], Does::Fill { src: 0x1180, .. }));
        // The one partly outside is still in the copy's way; without it nothing is.
        assert_eq!(plan(&does, 2, true, &mut None), Err(BEHIND_PLACED));
        does.pop();
        assert!(plan(&does, 2, true, &mut None).is_ok());
        // A buffer copy between them that writes what the fill reads: left alone.
        let mut does = vec![
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            Does::Copy { dst: 0x1040, src: 0x5000, len: 0x80, asked: false },
            fill(0x1080),
        ];
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 0);
        // Nothing in the air writes any of it: the CPU's fill is right.
        let mut does = vec![Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 }, Does::Fill { src: 0x1080, len: 0x100, asked: false, to: true }];
        assert_eq!(read_behind_placed(&mut does, &[(0x4000, 0x5000)]), 0);
        // Two copies in a row: the bytes are followed back through both.
        let mut does = vec![
            Does::Placed { dst: 0x9000, src: 0x7000, len: 0x200 },
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            fill(0x1080),
        ];
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 1);
        assert!(matches!(does[2], Does::Fill { src: 0x7080, .. }));
    }

    #[test]
    fn steps_in_the_way_are_refused() {
        let taken = copy(1000, 5000, 100, true);
        assert!(plan(&[taken, Does::Run], 2, true, &mut None).is_err());
        // A texture that itself waits for flights; a fill that cannot be
        // taken but waits.
        assert!(plan(&[taken, Does::Read { from: 1, to: 2, asked: true }], 2, true, &mut None).is_err());
        assert!(plan(&[Does::Fill { src: 1, len: 1, asked: true, to: false }], 2, true, &mut None).is_err());
        // Reads on the CPU of what it writes: behind it, not ahead of it.
        for read in [Does::Read { from: 900, to: 1001, asked: false }, stuck(1050, 3)] {
            assert!(plan(&[taken, read], 2, true, &mut None).is_err(), "{read:?} behind");
            assert_eq!(planned(&[read, taken]), [(1, 0)], "{read:?} ahead");
        }
        // Also of what is taken along.
        assert!(plan(&[taken, copy(3000, 1000, 10, false), stuck(3005, 1)], 2, true, &mut None).is_err());
        // Into itself, and copies without stage 2.
        assert!(plan(&[copy(1000, 1050, 100, true)], 2, true, &mut None).is_err());
        assert!(plan(&[taken], 1, true, &mut None).is_err());
        assert!(plan(&[fill(1000, 4, true), copy(1000, 5000, 100, false)], 1, true, &mut None).is_err());
    }

    #[test]
    fn a_refresh_of_another_host_copy_is_seen() {
        let does = [Does::Refresh { shadow: 7, from: 100, to: 200 }];
        assert!(!elsewhere(&does, 7, 100, 200));
        assert!(elsewhere(&does, 8, 199, 300));
        assert!(!elsewhere(&does, 8, 200, 300));
    }

    /// A value written behind a flight, or a read-back, is in no host copy
    /// before it lands.
    #[test]
    fn what_no_host_copy_holds_is_refused() {
        for index in [false, true] {
            let writers = Writers::new(vec![Writer { shadow: None, from: 100, to: 108, copy: false }], [(104, 120)], index);
            assert!(holder(&writers, 104, 120).is_err());
        }
    }

    /// One pass over the writers says of each range asked for what each
    /// writer looked at in turn does: of ranges that writers overlap, only
    /// touch, hold whole or lie in, empty writers, one over everything, and
    /// writers added behind the pass and ranges not asked for at first.
    #[test]
    fn one_pass_over_the_writers_says_what_each_in_turn_does() {
        let mut seed = 99u32;
        let mut random = move |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            ((seed >> 8) % n) as usize
        };
        let writer = |from: usize, to: usize| Writer { shadow: None, from, to, copy: false };
        let (mut met, mut apart) = (0, 0);
        for round in 0..300 {
            let n = random(60);
            let mut all: Vec<Writer> = (0..n)
                .map(|_| {
                    let from = random(1000);
                    writer(from, from + random(40))
                })
                .collect();
            if round % 3 == 0 {
                all.push(writer(0, 2000));
            }
            // Ends that touch, side by side.
            all.push(writer(500, 520));
            all.push(writer(520, 540));
            let asked: Vec<(usize, usize)> = (0..100)
                .map(|k| {
                    let from = if k % 7 == 0 { [480, 500, 519, 520, 540][k % 5] } else { random(1050) };
                    (from, from + random(if k % 13 == 0 { 600 } else { 60 }))
                })
                .collect();
            let mut swept = Writers::new(all.iter().map(|w| writer(w.from, w.to)).collect(), asked.iter().copied(), true);
            let mut each = Writers::new(all, [], false);
            for k in 0..150 {
                if k % 50 == 49 {
                    let from = random(1000);
                    swept.push(writer(from, from + 30));
                    each.push(writer(from, from + 30));
                }
                let (from, to) = match asked.get(k) {
                    Some(&r) => r,
                    None => {
                        let from = random(1050);
                        (from, from + random(60))
                    }
                };
                let wanted = if each.all.iter().any(|w| meet((w.from, w.to), (from, to))) {
                    met += 1;
                    Said::Refused(READ_BACK)
                } else {
                    apart += 1;
                    Said::Nothing
                };
                assert_eq!(each.said(from, to), wanted, "[{from}, {to})");
                assert_eq!(swept.said(from, to), wanted, "[{from}, {to}) in one pass");
            }
        }
        assert!(met > 5000 && apart > 5000, "{met} {apart}");
    }

    /// [`holder`] answers the same after one pass over the writers as when it
    /// looks at each: the host copy, or why none, among writers through three
    /// host copies and none, and a copy's destination added behind the pass.
    #[test]
    fn the_holder_is_the_same_after_one_pass() {
        if host().is_none() {
            return; // no host GPU
        }
        const LEN: usize = 64 << 10;
        let memory = vec![0u8; 4 * LEN];
        let start = (memory.as_ptr() as usize).next_multiple_of(LEN);
        for b in 0..3 {
            crate::shadow::register(0x7e57_0000 + b, (start + b * LEN) as u64, LEN as u64);
        }
        let copies: Vec<Arc<Shadow>> = (0..3).map(|b| crate::shadow::find((start + b * LEN) as u64, 64).unwrap()).collect();
        let mut seed = 7u32;
        let mut random = move |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            ((seed >> 8) % n) as usize
        };
        let (mut found, mut refused) = (0, 0);
        for _ in 0..200 {
            let all: Vec<(Option<usize>, usize, usize)> = (0..random(80))
                .map(|_| {
                    let b = random(3);
                    let from = start + b * LEN + random(LEN as u32 - 512);
                    let shadow = match random(4) {
                        0 => None,
                        1 => Some((b + 1) % 3),
                        _ => Some(b),
                    };
                    (shadow, from, from + 1 + random(3000))
                })
                .collect();
            let asked: Vec<(usize, usize)> = (0..50)
                .map(|_| {
                    let from = start + random(3 * LEN as u32 - 600);
                    (from, from + 1 + random(500))
                })
                .collect();
            let writer = |&(s, from, to): &(Option<usize>, usize, usize)| Writer { shadow: s.map(|s| copies[s].clone()), from, to, copy: false };
            let mut swept = Writers::new(all.iter().map(writer).collect(), asked.iter().copied(), true);
            let mut each = Writers::new(all.iter().map(writer).collect(), [], false);
            for (k, &(from, to)) in asked.iter().enumerate() {
                // A copy done here, behind the pass.
                if k == 25 {
                    let added = (Some(random(3)), from, to + 100);
                    swept.push(writer(&added));
                    each.push(writer(&added));
                }
                let answer = |w: &Writers| holder(w, from, to).map(|s| Arc::as_ptr(&s) as usize);
                let wanted = answer(&each);
                if wanted.is_ok() {
                    found += 1;
                } else {
                    refused += 1;
                }
                assert_eq!(answer(&swept), wanted, "[{from:#x}, {to:#x})");
            }
        }
        assert!(found > 1000 && refused > 1000, "{found} {refused}");
        for b in 0..3 {
            crate::shadow::unregister(0x7e57_0000 + b, (start + b * LEN) as u64);
        }
    }

    /// Joined or not, the copies into the buffer between leave each place's
    /// bytes where it says, at a multiple of 256, in the buffer; not joined,
    /// one behind the other as they came; joined, places side by side in one
    /// host copy and level take one copy.
    #[test]
    fn places_read_are_where_their_copies_put_them() {
        let mut seed = 5u32;
        let mut random = move |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            ((seed >> 8) % n) as usize
        };
        // Two host copies of 64 KiB, as bytes by address.
        let source = |copy: usize, at: usize| (copy * 131 + at * 7 + at / 251) as u8;
        let (mut fewer, mut tried) = (0, 0);
        for round in 0..400 {
            let mut places: Vec<(usize, usize, usize, u32)> = Vec::new();
            for _ in 0..1 + random(40) {
                let src = if round % 2 == 0 { random(256) * 256 } else { random(60_000) };
                let place = (random(2), src, 1 + random(600), random(2) as u32);
                if !places.contains(&place) {
                    places.push(place);
                }
            }
            for joined in [false, true] {
                let (at, copies, end) = lay_out(&places, joined).unwrap();
                assert!(end <= BETWEEN && end % 256 == 0);
                let mut between = vec![None; end as usize];
                for &(k, src, len, to) in &copies {
                    assert_eq!(to % 256, 0);
                    for i in 0..len {
                        assert!(between[to as usize + i].is_none(), "copies overlap: {copies:?}");
                        between[to as usize + i] = Some((places[k].0, places[k].3, source(places[k].0, src + i)));
                    }
                }
                for (k, &(copy, src, len, level)) in places.iter().enumerate() {
                    assert_eq!(at[k] % 256, 0, "{places:?}");
                    for i in 0..len {
                        assert_eq!(between[at[k] as usize + i], Some((copy, level, source(copy, src + i))), "place {k} of {places:?}, joined {joined}");
                    }
                }
                if joined {
                    tried += 1;
                    fewer += usize::from(copies.len() < places.len());
                } else {
                    // As before: each place behind the one before, as they came.
                    let mut end = 0u64;
                    for (k, place) in places.iter().enumerate() {
                        assert_eq!((at[k], copies[k]), (end, (k, place.1, place.2, end)));
                        end = (end + place.2 as u64).next_multiple_of(256);
                    }
                }
            }
        }
        assert!(fewer > tried / 4, "{fewer} of {tried}");
        // Too much for the buffer, joined or not.
        let big = [(0, 0, BETWEEN as usize / 2 + 1, 0), (0, 1 << 30, BETWEEN as usize / 2 + 1, 0)];
        assert!(lay_out(&big, false).is_err() && lay_out(&big, true).is_err());
    }

    /// Reads are all before writes, between two buffers and within one, and
    /// the buffers are usable in the lists that follow in the same call.
    #[test]
    fn the_card_copies_what_is_recorded() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let (a, a_data) = host.shared_buffer(1 << 16).unwrap();
        let (b, b_data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: mappings of 64 KiB.
        let (a_bytes, b_bytes) =
            unsafe { (std::slice::from_raw_parts_mut(a_data, 1 << 16), std::slice::from_raw_parts_mut(b_data, 1 << 16)) };
        for (i, (x, y)) in a_bytes.iter_mut().zip(b_bytes.iter_mut()).enumerate() {
            (*x, *y) = (i as u8 ^ (i >> 8) as u8, 0xee);
        }
        let was = a_bytes.to_vec();
        let own = host.own_list().unwrap();
        // Within `a` (there and back), from `a` to `b`, and a read alone.
        record(
            true,
            &own.list.list,
            &own.between,
            &[(&a, 33, 0, 100), (&a, 2000, 256, 100), (&a, 5001, 512, 7), (&a, 9, 1024, 4)],
            &[(&a, 2000, 0, 100), (&a, 33, 256, 100), (&b, 77, 512, 7)],
        );
        // A level behind it, of what it wrote.
        record(false, &own.list.list, &own.between, &[(&b, 77, 2048, 7)], &[(&b, 1077, 2048, 7)]);
        own.list.close();
        // A list behind it that uses the buffers in other ways.
        let next = host.new_list().unwrap();
        let (out, out_data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: an open list; live buffers.
        unsafe {
            next.list.CopyBufferRegion(&out, 0, &own.between, 1024, 4);
            next.list.CopyBufferRegion(&b, 4096, &a, 33, 100);
        }
        next.close();
        host.execute(&[&own.list, &next]);
        // With the debug layer (`VICTORY_D3D12_DEBUG=1`, diagnostics).
        assert_eq!(host.log_messages(), None);
        assert_eq!(a_bytes[2000..2100], was[33..133]);
        assert_eq!(a_bytes[33..133], was[2000..2100]);
        assert_eq!(b_bytes[77..84], was[5001..5008]);
        assert_eq!(b_bytes[1077..1084], was[5001..5008]);
        assert_eq!(b_bytes[4096..4196], was[2000..2100]);
        // SAFETY: a mapping of 64 KiB.
        assert_eq!(unsafe { std::slice::from_raw_parts(out_data, 4) }, &was[9..13]);
        assert!(b_bytes[..77].iter().all(|&x| x == 0xee));
        a_bytes[2000..2100].copy_from_slice(&was[2000..2100]);
        a_bytes[33..133].copy_from_slice(&was[33..133]);
        assert_eq!(a_bytes, &was[..]);
        // As the landing does: its next use records anew.
        POOL.lock().unwrap().push(own);
        let own = host.own_list().unwrap();
        own.list.close();
    }

    /// A bench of the planning of a frame's steps done on the card, part by
    /// part, as a street of the opening asks for it (3,200 fills a frame in
    /// six submissions, a few hundred places of the title's ring of constants
    /// read, eight to a page, through the host copy of a heap flights declare
    /// written whole, beside hundreds of other writers). In a process of its
    /// own, on a release build: `cargo test -p victory-gpu --release --lib
    /// planning_bench -- --ignored --nocapture --test-threads=1`
    /// (`BENCH_FRAMES`, `BENCH_SUBMISSIONS`, `BENCH_FILLS`, `BENCH_PLACES`,
    /// `BENCH_WRITERS`, `BENCH_RING_KB`, `BENCH_IN_THE_AIR` to change it). Prints the medians, per
    /// frame, of each part and of the whole.
    #[test]
    #[ignore = "a bench: wants a release build and a process of its own"]
    fn planning_bench() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let Some(host) = host() else {
            return;
        };
        let number = |name: &str, or: usize| std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(or);
        let frames = number("BENCH_FRAMES", 60);
        let submissions = number("BENCH_SUBMISSIONS", 6).max(1);
        let fills = number("BENCH_FILLS", 3200) / submissions;
        let places = (number("BENCH_PLACES", 300) / submissions).max(1);
        let writers_n = number("BENCH_WRITERS", 512).max(1);
        let ring = number("BENCH_RING_KB", 4096) << 10;
        const HEAP: usize = 64 << 20;
        const OTHER: usize = 16 << 20;
        let alloc = |len: usize| {
            // SAFETY: memory of our own, never freed.
            let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
            assert_ne!(at, 0);
            at
        };
        let (heap, other) = (alloc(HEAP), alloc(OTHER));
        crate::shadow::register(0x5eed_0001, heap as u64, HEAP as u64);
        crate::shadow::register(0x5eed_0002, other as u64, OTHER as u64);
        let heap_copy = crate::shadow::find(heap as u64, 64).unwrap();
        let other_copy = crate::shadow::find(other as u64, 64).unwrap();
        let mut seed = 0x1234_5678u64;
        let mut random = move |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n.max(1)
        };
        // The heap whole, small writes in it through the same host copy, and
        // others elsewhere (half of them a read-back, in no host copy).
        let mut all = vec![Writer { shadow: Some(heap_copy.clone()), from: heap, to: heap + HEAP, copy: false }];
        for k in 1..writers_n {
            let (base, len, shadow) = match k % 4 {
                0 | 2 => (heap, HEAP, Some(heap_copy.clone())),
                1 => (other, OTHER, Some(other_copy.clone())),
                _ => (other, OTHER, None),
            };
            let from = base + random(len - 8192);
            all.push(Writer { shadow, from, to: from + 16 + random(4096), copy: false });
        }
        let mut written = Vec::new();
        join_ranges(&mut written, all.iter().map(|w| (w.from, w.to)));
        // Nothing of the steps in it: what `blocked_by` costs when the
        // submission waits for nothing.
        let elsewhere_written = vec![(other, other + OTHER)];
        let slots = crate::descriptor::host::HostHeap::new(false, (fills * submissions + 64) as u32).unwrap();
        let set = |_: usize, index: u32, buffer: &ID3D12Resource, gpu: u64, size: u32| slots.constant_at(index, buffer, gpu, size);
        let lists: Vec<HostList> = (0..submissions).map(|_| host.new_list().unwrap()).collect();
        let (staging, _) = host.upload_buffer(64 << 10).unwrap();
        let ring_base = heap + (32 << 20);
        let mut ring_at = 0usize;
        // Per frame, nanoseconds: blocked, blocked by nothing, chosen, what
        // holds their bytes, the list, the slots.
        let mut parts: Vec<[u64; 6]> = Vec::new();
        let mut ops_n = 0;
        let in_the_air = number("BENCH_IN_THE_AIR", 4);
        let mut flying = std::collections::VecDeque::new();
        for _ in 0..frames {
            let mut frame = [0u64; 6];
            for (s, list) in lists.iter().enumerate() {
                drop(std::mem::take(&mut *list.deferred()));
                for j in 0..fills {
                    let place = j % places;
                    let at = ring_base + (ring_at + place * 512) % ring;
                    let len = 256 + 16 * (place % 16);
                    let slot = (s * fills + j) as u32;
                    list.defer_constants(staging.as_raw().cast(), at as *const u8, len, (0x5eed_0003, slot));
                }
                ring_at = (ring_at + places * 512) % ring;
                let runs = [list];
                let mut clock = std::time::Instant::now();
                let mut lap = |i: usize, frame: &mut [u64; 6]| {
                    let now = std::time::Instant::now();
                    frame[i] += (now - clock).as_nanos() as u64;
                    clock = now;
                };
                assert!(blocked_by(&written, &runs, false).is_some());
                lap(0, &mut frame);
                assert!(blocked_by(&elsewhere_written, &runs, false).is_none());
                lap(1, &mut frame);
                let (does, steps, chosen, _) = choose(&written, &runs, 2).unwrap().unwrap();
                lap(2, &mut frame);
                let planned = ops_of(&does, &steps, &chosen, all.iter().map(|w| Writer { shadow: w.shadow.clone(), ..*w }).collect(), &runs).unwrap();
                lap(3, &mut frame);
                let own = host.own_list().unwrap();
                let Planned { ops, reads, end } = planned;
                record_ops(&own, &ops, &reads, end);
                lap(4, &mut frame);
                point_slots(&ops, &own.between, &set);
                lap(5, &mut frame);
                ops_n = ops.len();
                // Given back when it has landed, behind a few others: the
                // slots showed another buffer before.
                flying.push_back(own);
                if flying.len() > in_the_air {
                    let own = flying.pop_front().unwrap();
                    drop(std::mem::take(&mut *own.list.deferred()));
                    POOL.lock().unwrap().push(own);
                }
            }
            parts.push(frame);
        }
        // The first frames warm up (host copies made, pages touched).
        let parts = &parts[frames / 4..];
        let median = |f: &dyn Fn(&[u64; 6]) -> u64| {
            let mut v: Vec<u64> = parts.iter().map(f).collect();
            v.sort_unstable();
            v[v.len() / 2] as f64 / 1e3
        };
        let names = ["blocked_by (blocked)", "blocked_by (nothing blocked)", "chosen", "what holds their bytes", "the list", "the slots"];
        eprintln!(
            "planning bench: {} frames of {submissions} submissions of {fills} fills ({ops_n} done on the card), {places} places each, {writers_n} writers, \
             ring {} KiB; medians per frame, us:",
            parts.len(),
            ring >> 10
        );
        for (i, name) in names.iter().enumerate() {
            eprintln!("  {name}: {:.1}", median(&|f| f[i]));
        }
        eprintln!("  card_steps planning (chosen..slots): {:.1}", median(&|f| f[2..].iter().sum()));
        for list in &lists {
            drop(std::mem::take(&mut *list.deferred()));
        }
        for own in flying {
            drop(std::mem::take(&mut *own.list.deferred()));
            POOL.lock().unwrap().push(own);
        }
    }

    /// The whole way, in a process of its own with the relay on:
    /// `VICTORY_RELAY=2 VICTORY_CARD_STEPS=2 cargo test -p victory-gpu --lib
    /// card_steps -- --ignored --test-threads=1`. A flight's list writes
    /// part of what the next submission's copy reads, the title wrote the
    /// rest; the copy is done on the card behind the flight, and a second
    /// one reads what the first wrote. Title memory ends as on the CPU.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_CARD_STEPS=2 and a process of its own"]
    fn a_copy_behind_a_flight_reads_what_the_flight_wrote() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const LEN: usize = 4 << 20;
        // Without it (`TEST_UNWATCHED=1`) the title's bytes cannot be put in
        // under a flight's writes: the flights that declared them are waited
        // for.
        let write_watch = if std::env::var_os("TEST_UNWATCHED").is_some() { 0 } else { 0x20_0000 };
        let Some(host) = host() else {
            return;
        };
        assert!(relay_exact() && stage() == 2, "set VICTORY_RELAY=2 VICTORY_CARD_STEPS=2");
        // Two title buffers: in the first a copy within it, from it into the
        // second, and back.
        let (title, start) = {
            // SAFETY: memory of our own, never freed.
            let base = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | write_watch, PAGE_READWRITE) }.cast::<u8>();
            assert!(!base.is_null());
            // SAFETY: `LEN` bytes just committed.
            (unsafe { std::slice::from_raw_parts_mut(base, LEN) }, base as usize)
        };
        const HALF: usize = LEN / 2;
        crate::shadow::register(0x1111, start as u64, HALF as u64);
        crate::shadow::register(0x2222, (start + HALF) as u64, HALF as u64);
        let first = crate::shadow::find(start as u64, 64).unwrap();
        let (slow_from, slow_to) = (host.uav_buffer(64 << 20).unwrap(), host.uav_buffer(64 << 20).unwrap());
        let before = DONE[1].load(Ordering::Relaxed);
        let mut lists = Vec::new();
        for round in 0..8usize {
            // The title writes; then a "shader" of a flight writes 300 bytes
            // of what the copy reads, behind some work.
            let seed = |i: usize| (i * 7 + round * 13 + i / 251) as u8;
            for (i, b) in title[4000..6000].iter_mut().enumerate() {
                *b = seed(i);
            }
            let (upload, data) = host.upload_buffer(4096).unwrap();
            for i in 0..300 {
                // SAFETY: inside the mapping.
                unsafe { data.add(i).write(0x80 | (round * 31 + i) as u8) };
            }
            let a = host.new_list().unwrap();
            first.refresh(&a, start as u64, HALF as u64);
            first.gpu_writes(&a, start as u64, HALF as u64);
            // SAFETY: an open list; live buffers.
            unsafe {
                for _ in 0..24 {
                    a.list.CopyBufferRegion(&slow_to, 0, &slow_from, 0, 64 << 20);
                }
                a.list.CopyBufferRegion(&first.buffer, 4500, &upload, 0, 300);
                a.list
                    .ResourceBarrier(&[transition(&first.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
            a.close();
            host.execute_own(&a);
            // With the flight in the air, beside what it writes.
            for (i, b) in title[5300..5400].iter_mut().enumerate() {
                *b = seed(1300 + i) ^ 0x5c;
            }
            // Thousands of runs of bytes of its own.
            for b in title[1_700_000..1_708_000].iter_mut().step_by(2) {
                *b = 1 + round as u8;
            }
            // Into the second buffer, and within the first.
            let b = host.new_list().unwrap();
            b.defer_copy((start + HALF + 100) as *mut u8, (start + 4001) as *const u8, 1500);
            b.defer_copy((start + 900_001) as *mut u8, (start + 4400) as *const u8, 777);
            b.defer_copy((start + HALF + 10_000) as *mut u8, (start + 1_700_000) as *const u8, 8000);
            // What depends on them: a copy of the first copy, upload memory
            // filled from that, and the first one's bytes copied over.
            b.defer_copy((start + 1_500_000) as *mut u8, (start + HALF + 600) as *const u8, 700);
            let (staging, staged) = b.upload(host, 4096).unwrap();
            b.defer_fill_buffer(&staging, staged, (start + 1_500_100) as *const u8, 500);
            b.defer_copy((start + HALF + 300) as *mut u8, (start + 8000) as *const u8, 64);
            b.close();
            host.execute_own(&b);
            // What the first wrote, read by the next submission.
            let c = host.new_list().unwrap();
            c.defer_copy((start + 1_200_000) as *mut u8, (start + HALF + 100) as *const u8, 1500);
            c.close();
            let number = host.execute_own(&c);
            settle_now(WHY_SYNC);
            assert!(FINISHED.load(Ordering::Acquire) >= number);
            let wanted: Vec<u8> = (0..2000)
                .map(|i| match i {
                    500..800 => 0x80 | (round * 31 + i - 500) as u8,
                    1300..1400 => seed(i) ^ 0x5c,
                    _ => seed(i),
                })
                .collect();
            assert!(title[4000..6000] == wanted[..], "what the flight wrote, round {round}");
            // (The copy over the first one's bytes came last.)
            let mut over = wanted[1..1501].to_vec();
            over[200..264].fill(0);
            assert!(title[HALF + 100..HALF + 1600] == over[..], "the copy to the other buffer, round {round}");
            assert!(title[1_500_000..1_500_700] == wanted[501..1201], "the copy behind a copy, round {round}");
            // SAFETY: the mapping, which the flight wrote and has landed.
            let staged = unsafe { std::slice::from_raw_parts(staged, 500) };
            assert!(staged == &wanted[601..1101], "the fill behind it, round {round}");
            assert!(title[900_001..900_778] == wanted[400..1177], "the copy within the buffer, round {round}");
            assert!(title[1_200_000..1_201_500] == over[..], "the copy of the copy, round {round}");
            assert!(title[HALF..HALF + 100].iter().all(|&x| x == 0));
            assert!(title[HALF + 1600..HALF + 10_000].iter().all(|&x| x == 0));
            assert!(title[HALF + 18_000..].iter().all(|&x| x == 0));
            let runs = &title[HALF + 10_000..HALF + 18_000];
            assert!(runs.chunks(2).all(|b| b == [1 + round as u8, 0]), "the runs, round {round}");
            a.keep(&upload);
            lists.extend([a, b, c]);
        }
        assert_eq!(host.log_messages(), None);
        let done = DONE[1].load(Ordering::Relaxed) - before;
        eprintln!("{done} of 48 copies were done on the card, {} submissions waited", DONE[3].load(Ordering::Relaxed));
        eprintln!("settles for title memory under shader writes: {}", LATE_STATS[WHY_STALE].load(Ordering::Relaxed));
        assert!(done >= 20, "only {done} copies were done on the card");
    }
}
