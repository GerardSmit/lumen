//! Join the relocatable objects of the parts of one program into one, as a linker does with `-r`: every section
//! stays as it is, and what the parts named to find each other becomes private.
use object::read::{self, Object, ObjectComdat, ObjectSection, ObjectSymbol, RelocationTarget};
use object::{elf, pe, write, BinaryFormat, ComdatKind, SectionFlags, SectionKind, SymbolFlags, SymbolKind, SymbolScope};
use std::collections::{HashMap, HashSet};

/// A table for an option of the linker, which refers to symbols by number.
const SHT_LLVM_ADDRSIG: u32 = 0x6fff_4c03;
/// The sections a COFF object can number.
const COFF_SECTIONS: usize = 0xfeff;

/// Whether objects for this target can be joined. Mach-O wants one section per name and relocates by the
/// addresses within the file, so its parts are linked as bitcode instead.
pub(super) fn supports(triple: &str) -> bool {
    let arch = triple.split('-').next().unwrap_or_default();
    ["x86_64", "aarch64", "arm64"].contains(&arch)
        && (triple.contains("windows") || triple.contains("linux"))
        && !triple.contains("macho")
}

fn read_error(e: read::Error) -> String { format!("cannot read an object of LLVM: {e}") }
fn write_error(e: write::Error) -> String { format!("cannot join the objects of LLVM: {e}") }

/// What the numbers of one input became.
#[derive(Default)]
struct Moved {
    sections: HashMap<read::SectionIndex, write::SectionId>,
    symbols: HashMap<read::SymbolIndex, write::SymbolId>,
}

/// Join `parts`, which are for the same target. `private` tells the names that only the parts know.
pub(super) fn objects(parts: &[Vec<u8>], private: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>, String> {
    let files = parts.iter().map(|p| read::File::parse(&p[..])).collect::<Result<Vec<_>, _>>().map_err(read_error)?;
    let first = files.first().ok_or("no objects to join")?;
    let mut out = write::Object::new(first.format(), first.architecture(), first.endianness());
    out.set_mangling(write::Mangling::None);
    out.flags = first.flags();
    let mut named: HashMap<&[u8], write::SymbolId> = HashMap::new();
    let mut moved = Vec::new();
    // Definitions come first: a part can refer to one of a later part. The symbol of a COMDAT has to follow
    // the one of its section, which the order of the input gives.
    for (n, file) in files.iter().enumerate() {
        moved.push(define(&mut out, file, n == 0, &mut named, &private)?);
    }
    if first.format() == BinaryFormat::Coff && moved.iter().map(|m| m.sections.len()).sum::<usize>() > COFF_SECTIONS {
        return Err("too many sections for one COFF object".into());
    }
    for (file, moved) in files.iter().zip(&mut moved) {
        for symbol in file.symbols().filter(|s| s.is_undefined()) {
            let name = symbol.name_bytes().map_err(read_error)?;
            if name.is_empty() { continue; }
            let id = match named.get(name) {
                Some(&id) => id,
                None if private(name) => return Err(format!("no part defines {}", String::from_utf8_lossy(name))),
                None => {
                    let id = out.add_symbol(write::Symbol {
                        name: name.to_vec(), value: 0, size: 0, kind: symbol.kind(), scope: SymbolScope::Unknown,
                        weak: symbol.is_weak(), section: write::SymbolSection::Undefined, flags: symbol_flags(symbol.flags(), true),
                    });
                    named.insert(name, id);
                    id
                }
            };
            moved.symbols.insert(symbol.index(), id);
        }
        for section in file.sections() {
            let Some(&id) = moved.sections.get(&section.index()) else { continue };
            for (offset, relocation) in section.relocations() {
                let symbol = match relocation.target() {
                    RelocationTarget::Symbol(symbol) => moved.symbols.get(&symbol).copied(),
                    _ => None,
                }.ok_or("an object of LLVM refers to something that was left out")?;
                // An addend within the code was copied with it, and is not in the one given here.
                out.add_relocation(id, write::Relocation { offset, symbol, addend: relocation.addend(), flags: relocation.flags() })
                    .map_err(write_error)?;
            }
        }
    }
    out.write().map_err(write_error)
}

/// Add the sections and definitions of one object.
fn define<'a>(
    out: &mut write::Object<'a>, file: &read::File<'a>, first: bool,
    named: &mut HashMap<&'a [u8], write::SymbolId>, private: &impl Fn(&[u8]) -> bool,
) -> Result<Moved, String> {
    let mut moved = Moved::default();
    let mut dropped = HashSet::new();
    let mut comdats = Vec::new();
    for comdat in file.comdats() {
        if file.format() != BinaryFormat::Coff || comdat.kind() != ComdatKind::Any {
            return Err("an object of LLVM has an unexpected group of sections".into());
        }
        let sections: Vec<_> = comdat.sections().collect();
        // Any of the equal definitions will do, such as those of a constant.
        let name = file.symbol_by_index(comdat.symbol()).and_then(|s| s.name_bytes()).map_err(read_error)?;
        if named.contains_key(name) { dropped.extend(sections); } else { comdats.push((comdat.symbol(), sections)); }
    }
    for section in file.sections() {
        let name = section.name_bytes().map_err(read_error)?;
        let kind = match section.kind() {
            SectionKind::Metadata | SectionKind::Elf(SHT_LLVM_ADDRSIG) => continue,
            // The writer knows no size of the entries to merge, so these are kept as they are.
            SectionKind::ReadOnlyString => SectionKind::ReadOnlyData,
            SectionKind::OtherString | SectionKind::DebugString => SectionKind::Other,
            kind => kind,
        };
        if dropped.contains(&section.index()) || !first && name == b".note.GNU-stack" { continue; }
        let flags = match section.flags() {
            // The writer sets these three itself.
            SectionFlags::Coff { characteristics } => SectionFlags::Coff {
                characteristics: characteristics & !(pe::IMAGE_SCN_ALIGN_MASK | pe::IMAGE_SCN_LNK_COMDAT | pe::IMAGE_SCN_LNK_NRELOC_OVFL),
            },
            SectionFlags::Elf { sh_flags } if sh_flags & u64::from(elf::SHF_GROUP | elf::SHF_LINK_ORDER | elf::SHF_COMPRESSED) == 0 => {
                SectionFlags::Elf { sh_flags: sh_flags & !u64::from(elf::SHF_MERGE | elf::SHF_STRINGS) }
            }
            _ => return Err(format!("an object of LLVM has an unexpected section {}", String::from_utf8_lossy(name))),
        };
        let id = out.add_section(Vec::new(), name.to_vec(), kind);
        out.section_mut(id).flags = flags;
        let align = section.align().max(1);
        if kind.is_bss() {
            out.append_section_bss(id, section.size(), align);
        } else {
            out.set_section_data(id, section.data().map_err(read_error)?, align);
        }
        moved.sections.insert(section.index(), id);
    }
    for symbol in file.symbols().filter(|s| !s.is_undefined()) {
        let name = symbol.name_bytes().map_err(read_error)?;
        let index = match symbol.section() {
            read::SymbolSection::Section(index) => index,
            read::SymbolSection::None => {
                if first && symbol.kind() == SymbolKind::File { out.add_file_symbol(name.to_vec()); }
                continue;
            }
            // Says which checks the code was built for: none, as when it is absent.
            read::SymbolSection::Absolute if name == b"@feat.00" => continue,
            _ => return Err(format!("an object of LLVM has an unexpected symbol {}", String::from_utf8_lossy(name))),
        };
        let Some(&section) = moved.sections.get(&index) else {
            if symbol.is_global() {
                if let Some(&id) = named.get(name) { moved.symbols.insert(symbol.index(), id); }
            }
            continue;
        };
        if symbol.kind() == SymbolKind::Section {
            moved.symbols.insert(symbol.index(), out.section_symbol(section));
            continue;
        }
        if symbol.is_weak() { return Err(format!("an object of LLVM has a weak symbol {}", String::from_utf8_lossy(name))); }
        let shared = symbol.is_global() && !private(name);
        let id = out.add_symbol(write::Symbol {
            name: name.to_vec(), value: symbol.address(), size: symbol.size(), kind: symbol.kind(),
            scope: if shared { symbol.scope() } else { SymbolScope::Compilation },
            weak: false, section: write::SymbolSection::Section(section), flags: symbol_flags(symbol.flags(), shared),
        });
        moved.symbols.insert(symbol.index(), id);
        if symbol.is_global() && named.insert(name, id).is_some() {
            return Err(format!("two parts define {}", String::from_utf8_lossy(name)));
        }
    }
    for (symbol, sections) in comdats {
        let symbol = *moved.symbols.get(&symbol).ok_or("a group of sections without its symbol")?;
        let sections = sections.iter().filter_map(|s| moved.sections.get(s).copied()).collect();
        out.add_comdat(write::Comdat { kind: ComdatKind::Any, symbol, sections });
    }
    Ok(moved)
}

/// The flags of a symbol of an ELF object, made local unless it is `shared`.
fn symbol_flags(
    flags: SymbolFlags<read::SectionIndex, read::SymbolIndex>, shared: bool,
) -> SymbolFlags<write::SectionId, write::SymbolId> {
    match flags {
        SymbolFlags::Elf { st_info, st_other } if shared => SymbolFlags::Elf { st_info, st_other },
        // The high half of the one is the binding, the low two bits of the other are the visibility.
        SymbolFlags::Elf { st_info, st_other } => SymbolFlags::Elf { st_info: st_info & 0xf, st_other: st_other & !3 },
        _ => SymbolFlags::None,
    }
}
