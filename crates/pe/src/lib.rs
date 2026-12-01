//! Reading the title's image well enough to know what we owe it.
//!
//! The title is a Windows binary: `/Data/Scarlet/game/game_scarlett_master.exe`, 120 MB of
//! PE32+. Before any of our own code can run it, something has to map it and answer the question
//! the whole launch rests on - **which functions does it ask other modules for?** That list, and
//! nothing else, is the size of the surface we must implement. The reference line carries 24
//! `ID3D12*` interfaces because that is what it found by running the title and being told; a
//! loader answers the same question by reading the import table, before a single instruction
//! executes, and answers it for every module the title names rather than only the graphics ones.
//!
//! So this crate is deliberately narrow. It maps headers, sections, and imports; it reports the
//! entry point, the TLS callbacks, and the load-config guard flags, because each of those is a
//! thing a loader must act on rather than merely describe. It does not relocate, does not build
//! an address space, and does not resolve anything: those need a process to load into, and the
//! point of keeping them out is that this half can be tested against the real image with no
//! title running, which is most of what we can do from here.
//!
//! One trap is worth naming early, since the image is big. **A 120 MB image is mostly data.** The
//! sections that hold code are a fraction of the file, and the file's virtual size and its file
//! size differ by a lot: `.rdata` in a title of this kind is tens of megabytes. Anything that
//! walks "the whole image" by virtual size and indexes file bytes by RVA will run off the end of
//! the file inside a resource directory. Every RVA read here goes through `read_at_rva`, which
//! maps through the section table and refuses rather than reading past the file.

use std::fmt;
use std::path::Path;

/// Data directory indices, PE32+. They are quoted rather than typed at each call site because
/// the first draft of this crate used 10 for TLS and 11 for the load config, which are actually
/// the load config and the bound-import table, and both readers returned plausible nonsense: the
/// title's TLS block came back as `0x138..0x0` and the guard flags came from a table of RVAs.
const DIRECTORY_EXPORT: usize = 0;
const DIRECTORY_IMPORT: usize = 1;
const DIRECTORY_RESOURCE: usize = 2;
const DIRECTORY_EXCEPTION: usize = 3;
const DIRECTORY_SECURITY: usize = 4;
const DIRECTORY_BASE_RELOC: usize = 5;
const DIRECTORY_DEBUG: usize = 6;
const DIRECTORY_TLS: usize = 9;
const DIRECTORY_LOAD_CONFIG: usize = 10;
const DIRECTORY_IAT: usize = 12;
const DIRECTORY_DELAY_IMPORT: usize = 13;

/// Largest image we will read into memory. The title is 120 MB and a debugging build could be
/// several times that; above this, refuse instead of trading the machine for a header dump.
const MAX_FILE: u64 = 2 << 30;

#[derive(Debug)]
pub enum Error {
    /// Truncated, or not a PE at all.
    TooShort(&'static str),
    /// The signature words are not `MZ` or `PE`.
    NotPe(&'static str),
    /// Anything other than PE32+. The title is PE32+ and we are not writing the 32-bit path
    /// until something needs it, so this says which magic was seen rather than guessing.
    Magic(u16),
    /// An RVA with no section covering it.
    Unmapped(u64),
    /// A table that runs past the end of a section: a corrupt or packed image.
    Overrun { rva: u64, what: &'static str },
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::TooShort(what) => write!(f, "the image ends where {what} should be"),
            Error::NotPe(what) => write!(f, "not a PE: {what}"),
            Error::Magic(m) => write!(f, "PE32+ expected, saw magic {m:#06x}"),
            Error::Unmapped(r) => write!(f, "nothing is mapped at RVA {r:#x}"),
            Error::Overrun { rva, what } => {
                write!(f, "{what} runs past its section at RVA {rva:#x}")
            }
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// One section. The name is kept as bytes-in-a-string because section names are 8 bytes with no
/// terminator, and `.text` of a compiler-built image can and does use all eight.
#[derive(Debug, Clone)]
pub struct Section {
    pub name: String,
    pub virtual_address: u64,
    pub virtual_size: u64,
    pub raw_pointer: u64,
    pub raw_size: u64,
    pub executable: bool,
    pub readable: bool,
    pub writable: bool,
    /// SHAREable, or DISCARDABLE, or a merged COMDAT: sections with it can overlap others.
    pub shareable: bool,
}

impl Section {
    fn covers(&self, rva: u64) -> bool {
        rva >= self.virtual_address && rva < self.virtual_address + self.virtual_size.max(self.raw_size)
    }
}

/// The guard flags in the load config directory. CFG (`GuardCF`) decides whether the loader must
/// build a guard-function bitmap and whether indirect calls are checked at run time; CET shadows
/// matter only on hardware that enforces them, which this is not, but they are reported because a
/// title that asks for them and does not get them behaves differently from one that never asked.
/// The load-config directory, reported and not interpreted.
///
/// The first draft of this crate read `GuardFlags` at offset `0x58` and printed "CET strict, XFG"
/// for a title that has neither. That offset is not fixed: it moves with the SDK the image was
/// linked against, and the title's config is 312 bytes, longer than any layout that can be checked
/// offline here. A loader that guesses it gets a plausible-looking word - the title's `+0x58` is
/// the pointer `0x1467e2038`, which has bits in the guard range and would have said CET was on -
/// and then behaves as though control flow guard is enforced when nothing enforces it.
///
/// So the words are handed back with their offsets and nothing is named. Whoever knows the layout
/// this 312-byte config follows should name it here and add a test against the title's own bytes.
#[derive(Debug, Clone)]
pub struct LoadConfig {
    pub rva: u64,
    pub size: u32,
    /// Non-zero 8-byte words, as (offset from the start of the config, value). Zero words are left
    /// out: they are the majority and saying "zero" forty times is noise.
    pub words: Vec<(u32, u64)>,
}

/// The TLS directory. A title with callbacks must run them before its entry point, in the order
/// the directory lists, with `DLL_PROCESS_ATTACH`; skipping them is the kind of bug that shows up
/// a few minutes into play as a null dereference in a subsystem nobody thought about.
#[derive(Debug, Clone)]
pub struct Tls {
    pub callbacks: Vec<u64>,
    pub data_start: u64,
    pub data_end: u64,
}

/// One name in a DLL's export table.
#[derive(Debug, Clone)]
pub struct Export {
    /// The name as callers bind to it.
    pub name: String,
    /// The ordinal, with the table's base already added.
    pub ordinal: u32,
    /// Where the code sits, relative to the image base. For a forwarded entry, the string instead.
    pub rva: u64,
    /// True when this forwards to another DLL rather than defining the function.
    pub forwarded: bool,
}

/// One imported DLL and the names or ordinals it is asked for.
#[derive(Debug, Clone)]
pub struct Dll {
    pub name: String,
    /// Names, in table order. Empty if the whole DLL is imported by ordinal.
    pub names: Vec<String>,
    /// Ordinals, in table order, for entries with the high bit set.
    pub ordinals: Vec<u16>,
}

impl Dll {
    pub fn count(&self) -> usize {
        self.names.len() + self.ordinals.len()
    }
}

/// A mapped image header set plus the file bytes behind it.
pub struct Image {
    bytes: Vec<u8>,
    /// Offset into `bytes` of the COFF header, that is, just past `PE\0\0`.
    coff: usize,
    optional_magic: u16,
    number_of_sections: u16,
    image_base: u64,
    entry_rva: u64,
    size_of_image: u64,
    subsystem: u16,
    dll_characteristics: u16,
    sections: Vec<Section>,
    /// Data directories, indexed as the PE defines them, already widened to a common width.
    directories: Vec<(u64, u32)>,
}

/// Printing an `Image` must not print the image: it is 120 MB of bytes and a panic that wants the
/// header would drown the log. This prints what the header says.
impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("machine", &format_args!("{:#06x}", self.machine()))
            .field("base", &format_args!("{:#x}", self.image_base))
            .field("entry", &format_args!("{:#x}", self.entry_point()))
            .field("sections", &self.sections)
            .finish()
    }
}

impl Image {
    pub fn open(path: impl AsRef<Path>) -> Result<Image, Error> {
        let path = path.as_ref();
        let meta = std::fs::metadata(path)?;
        if meta.len() > MAX_FILE {
            return Err(Error::TooShort("the file is larger than we will read"));
        }
        let bytes = std::fs::read(path)?;
        Image::parse(bytes)
    }

    pub fn parse(bytes: Vec<u8>) -> Result<Image, Error> {
        if bytes.len() < 0x40 {
            return Err(Error::TooShort("the DOS header"));
        }
        if &bytes[0..2] != b"MZ" {
            return Err(Error::NotPe("no MZ at offset 0"));
        }
        let lfanew = u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
        if lfanew + 24 > bytes.len() {
            return Err(Error::TooShort("the PE signature"));
        }
        if &bytes[lfanew..lfanew + 4] != b"PE\0\0" {
            return Err(Error::NotPe("no PE signature where e_lfanew points"));
        }
        let coff = lfanew + 4;
        let machine = u16::from_le_bytes([bytes[coff], bytes[coff + 1]]);
        let number_of_sections = u16::from_le_bytes([bytes[coff + 2], bytes[coff + 3]]);
        let size_of_optional =
            u16::from_le_bytes([bytes[coff + 16], bytes[coff + 17]]) as usize;
        let optional = coff + 20;
        if optional + size_of_optional > bytes.len() {
            return Err(Error::TooShort("the optional header"));
        }
        let optional_magic = u16::from_le_bytes([bytes[optional], bytes[optional + 1]]);
        if optional_magic != 0x20b {
            return Err(Error::Magic(optional_magic));
        }
        // PE32+ layout. Names carry the offset they were read from because the two magics move
        // everything after the first few fields, and a wrong offset here is silent.
        let entry_rva = u32::from_le_bytes(rd(&bytes, optional + 16)) as u64;
        let image_base = u64::from_le_bytes(rd8(&bytes, optional + 24));
        let size_of_image = u32::from_le_bytes(rd(&bytes, optional + 56)) as u64;
        let subsystem = u16::from_le_bytes([bytes[optional + 68], bytes[optional + 69]]);
        let dll_characteristics = u16::from_le_bytes([bytes[optional + 70], bytes[optional + 71]]);
        let directories_offset = optional + 112;
        let count = u32::from_le_bytes(rd(&bytes, optional + 108)) as usize;
        let mut directories = Vec::with_capacity(count.min(16));
        for i in 0..count.min(16) {
            let at = directories_offset + i * 8;
            if at + 8 > bytes.len() {
                break;
            }
            directories.push((
                u32::from_le_bytes(rd(&bytes, at)) as u64,
                u32::from_le_bytes(rd(&bytes, at + 4)),
            ));
        }

        let mut sections = Vec::with_capacity(number_of_sections as usize);
        let table = optional + size_of_optional;
        for i in 0..number_of_sections as usize {
            let s = table + i * 40;
            if s + 40 > bytes.len() {
                return Err(Error::TooShort("a section header"));
            }
            let name = String::from_utf8_lossy(&bytes[s..s + 8])
                .trim_end_matches('\0')
                .to_string();
            let virtual_size = u32::from_le_bytes(rd(&bytes, s + 8)) as u64;
            let virtual_address = u32::from_le_bytes(rd(&bytes, s + 12)) as u64;
            let raw_size = u32::from_le_bytes(rd(&bytes, s + 16)) as u64;
            let raw_pointer = u32::from_le_bytes(rd(&bytes, s + 20)) as u64;
            let chars = u32::from_le_bytes(rd(&bytes, s + 36));
            sections.push(Section {
                name,
                virtual_address,
                virtual_size,
                raw_pointer,
                raw_size,
                executable: chars & 0x2000_0000 != 0,
                readable: chars & 0x4000_0000 != 0,
                writable: chars & 0x8000_0000 != 0,
                shareable: chars & 0x0800_0000 != 0,
            });
        }
        if sections.is_empty() {
            return Err(Error::NotPe("no sections at all"));
        }
        let _ = machine;
        Ok(Image {
            bytes,
            coff,
            optional_magic,
            number_of_sections,
            image_base,
            entry_rva,
            size_of_image,
            subsystem,
            dll_characteristics,
            sections,
            directories,
        })
    }

    pub fn machine(&self) -> u16 {
        u16::from_le_bytes([self.bytes[self.coff], self.bytes[self.coff + 1]])
    }

    pub fn magic(&self) -> u16 {
        self.optional_magic
    }

    pub fn image_base(&self) -> u64 {
        self.image_base
    }

    pub fn entry_point(&self) -> u64 {
        self.image_base + self.entry_rva
    }

    pub fn entry_rva(&self) -> u64 {
        self.entry_rva
    }

    pub fn size_of_image(&self) -> u64 {
        self.size_of_image
    }

    pub fn sections(&self) -> &[Section] {
        &self.sections
    }

    pub fn section_count(&self) -> u16 {
        self.number_of_sections
    }

    pub fn subsystem(&self) -> u16 {
        self.subsystem
    }

    pub fn subsystem_name(&self) -> &'static str {
        match self.subsystem {
            1 => "native",
            2 => "windows gui",
            3 => "windows console",
            _ => "other",
        }
    }

    pub fn aslr(&self) -> bool {
        self.dll_characteristics & 0x0040 != 0
    }

    /// `IMAGE_DLLCHARACTERISTICS_NX_COMPAT` is set when the image *permits* DEP. An image without
    /// it expects to execute its data pages, and a loader that enforces NX anyway will fault it
    /// somewhere unrelated to the real problem.
    pub fn nx(&self) -> bool {
        self.dll_characteristics & 0x0100 != 0
    }

    pub fn high_entropy_va(&self) -> bool {
        self.dll_characteristics & 0x0020 != 0
    }

    pub fn dynamic_base(&self) -> bool {
        self.dll_characteristics & 0x0040 != 0
    }

    /// The directory at `index`, as (RVA, size). Absent directories come back as zeros rather
    /// than an error, which is what "absent" means in the format.
    pub fn directory(&self, index: usize) -> (u64, u32) {
        self.directories.get(index).copied().unwrap_or((0, 0))
    }

    /// File bytes at an RVA, refusing rather than reading past the file. The whole image is
    /// addressable; only some of it exists in the file.
    fn read_at_rva(&self, rva: u64, len: usize) -> Result<&[u8], Error> {
        let s = self
            .sections
            .iter()
            .find(|s| s.covers(rva))
            .ok_or(Error::Unmapped(rva))?;
        let inside = rva - s.virtual_address;
        let start = s.raw_pointer + inside;
        let end = start + len as u64;
        if s.raw_size == 0 || end > s.raw_pointer + s.raw_size || end > self.bytes.len() as u64 {
            return Err(Error::Overrun {
                rva,
                what: "a table",
            });
        }
        Ok(&self.bytes[start as usize..end as usize])
    }

    fn u64_at(&self, rva: u64) -> Result<u64, Error> {
        let b = self.read_at_rva(rva, 8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn string_at(&self, rva: u64) -> Result<String, Error> {
        let s = self
            .sections
            .iter()
            .find(|s| s.covers(rva))
            .ok_or(Error::Unmapped(rva))?;
        let inside = rva - s.virtual_address;
        let start = s.raw_pointer + inside;
        if start >= self.bytes.len() as u64 {
            return Err(Error::Overrun {
                rva,
                what: "a string",
            });
        }
        let rest = &self.bytes[start as usize..];
        let end = rest.iter().position(|&c| c == 0).unwrap_or(0).min(512);
        Ok(String::from_utf8_lossy(&rest[..end]).to_string())
    }

    /// The import table: which modules this image asks of the loader, and what it asks for.
    ///
    /// Two thunks per import exist in the format, `OriginalFirstThunk` (the names, bound never)
    /// and `FirstThunk` (the slots the loader fills). Some linkers emit only `FirstThunk` and
    /// write the names through it, so a loader that reads only the original thunk reports an
    /// import with no functions and then fails mysteriously at the first call. Both are tried.
    pub fn imports(&self) -> Result<Vec<Dll>, Error> {
        let (rva, _) = self.directory(DIRECTORY_IMPORT);
        if rva == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut at = rva;
        // One descriptor is 20 bytes; the table ends at an all-zero one. The cap is because a
        // malformed table can point somewhere that reads as a descriptor forever.
        for _ in 0..4096 {
            let d = self.read_at_rva(at, 20)?;
            let original = u32::from_le_bytes(rd(d, 0)) as u64;
            let name_rva = u32::from_le_bytes(rd(d, 12)) as u64;
            let first = u32::from_le_bytes(rd(d, 16)) as u64;
            if original == 0 && name_rva == 0 && first == 0 {
                break;
            }
            if std::env::var("PE_DEBUG").is_ok() {
                eprintln!("descriptor at {at:#x}: original {original:#x} name {name_rva:#x} first {first:#x}");
            }
            let thunk = if original != 0 { original } else { first };
            let name = self.string_at(name_rva)?;
            let mut dll = Dll {
                name,
                names: Vec::new(),
                ordinals: Vec::new(),
            };
            let mut t = thunk;
            for _ in 0..65536 {
                let entry = self.u64_at(t)?;
                if entry == 0 {
                    break;
                }
                if entry & (1u64 << 63) != 0 {
                    dll.ordinals.push((entry & 0xffff) as u16);
                } else {
                    // IMAGE_IMPORT_BY_NAME: 16-bit hint, then the ASCII name.
                    let where_name = entry & 0x7fff_ffff;
                    let b = self.read_at_rva(where_name, 2)?;
                    let len = b.len();
                    let _ = len;
                    dll.names.push(self.string_at(where_name + 2)?);
                }
                t += 8;
            }
            out.push(dll);
            at += 20;
        }
        Ok(out)
    }

    /// The export directory: what this image offers to whatever loads it.
    ///
    /// This exists for one check, and the check is the point: we cross-compile DLLs here, and the
    /// question after building one is never "did it compile" but "does it export exactly the names
    /// the title's import table asks for". Read the title's imports, read our DLL's exports, diff
    /// them. Anything else is hoping the linker spelled our functions the way the title expects.
    pub fn exports(&self) -> Result<Vec<Export>, Error> {
        let (dir, size) = self.directory(DIRECTORY_EXPORT);
        if dir == 0 {
            return Ok(Vec::new());
        }
        let head = self.read_at_rva(dir, 40)?;
        let ordinal_base = u32::from_le_bytes(rd(head, 16));
        let n_functions = u32::from_le_bytes(rd(head, 20)) as usize;
        let n_names = u32::from_le_bytes(rd(head, 24)) as usize;
        let fns = u32::from_le_bytes(rd(head, 28)) as u64;
        let names = u32::from_le_bytes(rd(head, 32)) as u64;
        let ordinals = u32::from_le_bytes(rd(head, 36)) as u64;
        // A cap before any loop, for the same reason the import walk has one: these counts come from
        // bytes, and bytes can claim anything.
        if n_names > 65_536
            || n_functions > 65_536
            || fns == 0
            || (n_names > 0 && (names == 0 || ordinals == 0))
        {
            return Err(Error::Overrun {
                rva: dir,
                what: "export directory claims counts no real image would carry",
            });
        }
        let mut out = Vec::with_capacity(n_names.min(4096));
        for i in 0..n_names {
            let name_rva = u32::from_le_bytes(rd(self.read_at_rva(names + 4 * i as u64, 4)?, 0)) as u64;
            let two = self.read_at_rva(ordinals + 2 * i as u64, 2)?;
            let index = u16::from_le_bytes([two[0], two[1]]) as usize;
            if index >= n_functions {
                return Err(Error::Overrun {
                    rva: ordinals,
                    what: "export name points past the function array",
                });
            }
            let target = u32::from_le_bytes(rd(self.read_at_rva(fns + 4 * index as u64, 4)?, 0)) as u64;
            // A forwarded entry holds the RVA of a string naming another DLL, not code. Telling the
            // two apart matters: an export that forwards is not an implementation.
            let forwarded = size > 0 && target >= dir && target < dir + size as u64;
            out.push(Export {
                name: self.string_at(name_rva)?,
                ordinal: ordinal_base + index as u32,
                rva: target,
                forwarded,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// The TLS directory: callbacks to run before the entry point, and the block to zero-fill.
    pub fn tls(&self) -> Result<Option<Tls>, Error> {
        let (rva, _) = self.directory(DIRECTORY_TLS);
        if rva == 0 {
            return Ok(None);
        }
        // IMAGE_TLS_DIRECTORY64: start at 0, end at 8, callback array pointer at 16. The three
        // are **virtual addresses**, not RVAs - the one place in the directories where the format
        // stores a VA - so each must have the image base taken back off before it indexes the
        // file. Skipping that step reads garbage that still looks like a low RVA.
        let start = self.u64_at(rva)?;
        let end = self.u64_at(rva + 8)?;
        let callbacks_va = self.u64_at(rva + 16)?;
        let mut callbacks = Vec::new();
        if callbacks_va != 0 {
            let mut at = callbacks_va.wrapping_sub(self.image_base);
            for _ in 0..1024 {
                let c = self.u64_at(at)?;
                if c == 0 {
                    break;
                }
                callbacks.push(c);
                at += 8;
            }
        }
        Ok(Some(Tls {
            callbacks,
            data_start: start,
            data_end: end,
        }))
    }

    /// The load-config directory, if present. See `LoadConfig` for why nothing in it is named.
    pub fn load_config(&self) -> Result<Option<LoadConfig>, Error> {
        let (rva, size) = self.directory(DIRECTORY_LOAD_CONFIG);
        if rva == 0 || size == 0 {
            return Ok(None);
        }
        let mut words = Vec::new();
        let mut at = 0u32;
        while at + 8 <= size {
            let v = self.u64_at(rva + at as u64)?;
            if v != 0 {
                words.push((at, v));
            }
            at += 8;
        }
        Ok(Some(LoadConfig { rva, size, words }))
    }

    /// A short human summary, the thing `main` prints.
    pub fn summary(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!(
            "machine {:#06x}  magic {:#06x}  {} subsystem  base {:#x}  image {:#x} bytes\n",
            self.machine(),
            self.optional_magic,
            self.subsystem_name(),
            self.image_base,
            self.size_of_image
        ));
        s.push_str(&format!(
            "entry {:#x}  sections {}  aslr {}  nx {}  high-entropy VA {}\n",
            self.entry_point(),
            self.number_of_sections,
            self.aslr(),
            self.nx(),
            self.high_entropy_va()
        ));
        if let Some(c) = self.load_config().unwrap_or(None) {
            s.push_str(&format!(
                "load config {} bytes at {:#x}, {} non-zero words: {}\n",
                c.size,
                c.rva,
                c.words.len(),
                c.words
                    .iter()
                    .map(|(o, v)| format!("+{o:#x}={v:#x}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
        if let Some(t) = self.tls().unwrap_or(None) {
            s.push_str(&format!(
                "tls: {} callbacks, data {:#x}..{:#x}\n",
                t.callbacks.len(),
                t.data_start,
                t.data_end
            ));
        }
        let present: Vec<String> = (0..self.directories.len())
            .filter(|&i| self.directory(i).0 != 0)
            .map(|i| format!("{}:{:#x}", directory_name(i), self.directory(i).0))
            .collect();
        s.push_str(&format!("directories: {}\n", present.join("  ")));
        for sec in &self.sections {
            s.push_str(&format!(
                "  {:<9} va {:#010x} vsz {:#09x} raw {:#09x} {}{}{}\n",
                sec.name,
                sec.virtual_address,
                sec.virtual_size,
                sec.raw_size,
                if sec.executable { "x" } else { "-" },
                if sec.writable { "w" } else { "-" },
                if sec.readable { "r" } else { "-" }
            ));
        }
        s
    }
}

/// The directory names, for the summary. Anything the PE does not define says so.
fn directory_name(index: usize) -> &'static str {
    match index {
        DIRECTORY_EXPORT => "export",
        DIRECTORY_IMPORT => "import",
        DIRECTORY_RESOURCE => "resource",
        DIRECTORY_EXCEPTION => "exception",
        DIRECTORY_SECURITY => "security",
        DIRECTORY_BASE_RELOC => "reloc",
        DIRECTORY_DEBUG => "debug",
        DIRECTORY_TLS => "tls",
        DIRECTORY_LOAD_CONFIG => "loadconfig",
        DIRECTORY_IAT => "iat",
        DIRECTORY_DELAY_IMPORT => "delayimport",
        _ => "other",
    }
}

fn rd(b: &[u8], at: usize) -> [u8; 4] {
    [b[at], b[at + 1], b[at + 2], b[at + 3]]
}

fn rd8(b: &[u8], at: usize) -> [u8; 8] {
    [
        b[at], b[at + 1], b[at + 2], b[at + 3], b[at + 4], b[at + 5], b[at + 6], b[at + 7],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hand-built PE32+ with two sections and one import of two functions, one of them an
    /// ordinal. Building it here rather than carrying a binary in the repo keeps the test honest:
    /// every byte is one the test chose, so a parser that passes by accident says so.
    fn sample() -> Vec<u8> {
        let mut b = vec![0u8; 0x1000];
        b[0..2].copy_from_slice(b"MZ");
        let lfanew = 0x80usize;
        b[0x3C..0x40].copy_from_slice(&(lfanew as u32).to_le_bytes());
        b[lfanew..lfanew + 4].copy_from_slice(b"PE\0\0");
        let coff = lfanew + 4;
        b[coff..coff + 2].copy_from_slice(&0x8664u16.to_le_bytes()); // AMD64
        b[coff + 2..coff + 4].copy_from_slice(&2u16.to_le_bytes()); // two sections
        let size_optional = 240u16;
        b[coff + 16..coff + 18].copy_from_slice(&size_optional.to_le_bytes());
        let opt = coff + 20;
        b[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes()); // PE32+
        b[opt + 16..opt + 20].copy_from_slice(&0x10a0u32.to_le_bytes()); // address of entry
        b[opt + 24..opt + 32].copy_from_slice(&0x1_4000_0000u64.to_le_bytes()); // image base
        b[opt + 56..opt + 60].copy_from_slice(&0x6000u32.to_le_bytes()); // size of image
        b[opt + 68..opt + 70].copy_from_slice(&3u16.to_le_bytes()); // console
        b[opt + 70..opt + 72].copy_from_slice(&0x0160u16.to_le_bytes()); // dynamic base, high VA
        b[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes()); // sixteen directories
        // Directory 1: imports, at RVA 0x2000, size 40.
        b[opt + 112 + 8..opt + 112 + 12].copy_from_slice(&0x2000u32.to_le_bytes());
        b[opt + 112 + 12..opt + 112 + 16].copy_from_slice(&40u32.to_le_bytes());
        // Directory 9: TLS, at RVA 0x20a0.
        b[opt + 112 + 9 * 8..opt + 112 + 9 * 8 + 4].copy_from_slice(&0x20a0u32.to_le_bytes());
        b[opt + 112 + 9 * 8 + 4..opt + 112 + 9 * 8 + 8].copy_from_slice(&24u32.to_le_bytes());
        // IMAGE_TLS_DIRECTORY64, file 0x6a0. Its three addresses are **virtual addresses** - the
        // format stores them with the image base already added - and the callback array pointer
        // is at +16, not +24, which is the array's own index field.
        let base = 0x1_4000_0000u64;
        b[0x6a0..0x6a8].copy_from_slice(&(base + 0x1000).to_le_bytes());
        b[0x6a8..0x6b0].copy_from_slice(&(base + 0x1200).to_le_bytes());
        b[0x6b0..0x6b8].copy_from_slice(&(base + 0x20c0).to_le_bytes());
        // Two callbacks at RVA 0x20c0 -> file 0x6c0, then the terminator.
        b[0x6c0..0x6c8].copy_from_slice(&(base + 0x10a0).to_le_bytes());
        b[0x6c8..0x6d0].copy_from_slice(&(base + 0x11b0).to_le_bytes());

        let table = opt + size_optional as usize;
        // .text at RVA 0x1000, file offset 0x400
        write_section(&mut b, table, b".text", 0x1000, 0x200, 0x400, 0x200, 0x6000_0020);
        // .rdata at RVA 0x2000, file offset 0x600
        write_section(&mut b, table + 40, b".rdata", 0x2000, 0x400, 0x600, 0x400, 0x4000_0040);

        // Import descriptor at RVA 0x2000, the file's .rdata base, and every table it points at
        // laid out the way a linker lays them out: the descriptor array is 20 bytes per DLL plus a
        // zero terminator, so the first free RVA is 0x2028. The first sample had the import name
        // table at 0x2020, which sits inside the terminator's slot, and the parser correctly read
        // that as a second DLL with a name pointing into nothing - a good accident, since it means
        // the walk does not silently trust adjacent bytes.
        let d = 0x600;
        b[d..d + 4].copy_from_slice(&0x2030u32.to_le_bytes()); // original first thunk
        b[d + 12..d + 16].copy_from_slice(&0x2070u32.to_le_bytes()); // name
        b[d + 16..d + 20].copy_from_slice(&0x2050u32.to_le_bytes()); // first thunk (the IAT)
        // INT at RVA 0x2030 -> file 0x630: a named entry, an ordinal, then the terminator.
        b[0x630..0x638].copy_from_slice(&0x2090u64.to_le_bytes());
        b[0x638..0x640].copy_from_slice(&((1u64 << 63) | 5u64).to_le_bytes());
        // The IAT at 0x2050 stays zero: the loader fills it, we only read the names.
        // DLL name at RVA 0x2070 -> file 0x670.
        b[0x670..0x679].copy_from_slice(b"kernel32\0");
        // IMAGE_IMPORT_BY_NAME at RVA 0x2090 -> file 0x690: a 16-bit hint, then the ASCII name.
        b[0x690..0x692].copy_from_slice(&0u16.to_le_bytes());
        b[0x692..0x69f].copy_from_slice(b"GetLastError\0");
        b
    }

    /// One section header, written at `at`. Virtual size and file size are passed separately
    /// because they differ routinely: a section with bytes in memory and none in the file is the
    /// case `read_at_rva` exists to refuse.
    // The parameter list is the section-header layout, field for field; folding it into a struct
    // would hide the correspondence this fixture exists to assert.
    #[allow(clippy::too_many_arguments)]
    fn write_section(
        b: &mut [u8],
        at: usize,
        name: &[u8],
        va: u32,
        vsz: u32,
        raw: u32,
        rsz: u32,
        chars: u32,
    ) {
        // Section names are eight bytes, space or zero padded, never terminated.
        let mut n = [0u8; 8];
        let take = name.len().min(8);
        n[..take].copy_from_slice(&name[..take]);
        b[at..at + 8].copy_from_slice(&n);
        b[at + 8..at + 12].copy_from_slice(&vsz.to_le_bytes());
        b[at + 12..at + 16].copy_from_slice(&va.to_le_bytes());
        b[at + 16..at + 20].copy_from_slice(&rsz.to_le_bytes());
        b[at + 20..at + 24].copy_from_slice(&raw.to_le_bytes());
        b[at + 36..at + 40].copy_from_slice(&chars.to_le_bytes());
    }

    #[test]
    fn reads_the_headers() {
        let img = Image::parse(sample()).expect("the sample parses");
        assert_eq!(img.machine(), 0x8664);
        assert_eq!(img.image_base(), 0x1_4000_0000);
        assert_eq!(img.entry_point(), 0x1_4000_10a0);
        assert_eq!(img.subsystem_name(), "windows console");
        assert!(img.aslr());
        assert!(img.high_entropy_va());
        assert!(img.nx(), "the NX_COMPAT bit is set in the sample, so DEP may be enforced");
        assert_eq!(img.sections().len(), 2);
    }

    #[test]
    fn reads_names_and_ordinals_together() {
        let img = Image::parse(sample()).expect("the sample parses");
        let imports = img.imports().expect("the import table reads");
        assert_eq!(imports.len(), 1);
        assert_eq!(imports[0].name, "kernel32");
        assert_eq!(imports[0].names, vec!["GetLastError".to_string()]);
        assert_eq!(imports[0].ordinals, vec![5]);
        assert_eq!(imports[0].count(), 2);
    }

    #[test]
    fn an_image_with_no_imports_is_not_an_error() {
        let mut s = sample();
        // Blank the import directory.
        let opt = 0x80 + 4 + 20;
        for i in 0..8 {
            s[opt + 112 + 8 + i] = 0;
        }
        let img = Image::parse(s).expect("the sample parses");
        assert!(img.imports().expect("absent is not an error").is_empty());
    }

    #[test]
    fn tls_callbacks_are_found_through_virtual_addresses() {
        let img = Image::parse(sample()).expect("the sample parses");
        let tls = img.tls().expect("the tls directory reads").expect("tls is present");
        assert_eq!(tls.data_start, 0x1_4000_1000);
        assert_eq!(tls.data_end, 0x1_4000_1200);
        assert_eq!(tls.callbacks, vec![0x1_4000_10a0, 0x1_4000_11b0]);
    }

    #[test]
    fn refuses_a_file_that_is_not_a_pe() {
        assert!(Image::parse(b"not a pe at all, not even close".to_vec()).is_err());
    }

    #[test]
    fn refuses_32_bit_rather_than_guessing() {
        let mut s = sample();
        let opt = 0x80 + 4 + 20;
        s[opt..opt + 2].copy_from_slice(&0x10bu16.to_le_bytes());
        match Image::parse(s) {
            Err(Error::Magic(0x10b)) => {}
            other => panic!("expected a magic refusal, got {other:?}"),
        }
    }

    #[test]
    fn an_rva_in_a_section_with_no_file_backing_is_refused() {
        let img = Image::parse(sample()).expect("the sample parses");
        // BSS-like: an RVA past the file-backed part of .rdata.
        let err = img.read_at_rva(0x23ff, 64).unwrap_err();
        assert!(matches!(err, Error::Overrun { .. }), "{err}");
    }
}

