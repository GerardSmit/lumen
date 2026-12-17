"""Translate a guest code address using the matching unstripped fixture ELF."""
import argparse
import json
from pathlib import Path


def symbol(table, name):
    hits = table.get_symbol_by_name(name) or []
    if len(hits) != 1:
        raise ValueError(f"expected a unique ELF symbol {name!r}")
    return hits[0]


def verify_id(elf, table, build_id):
    ident = symbol(table, "lumen_test_build_id")
    section = elf.get_section(ident["st_shndx"])
    start = ident["st_value"] - section["sh_addr"]
    data = section.data()[start:start + ident["st_size"]]
    if len(data) != 4 or int.from_bytes(data, "little" if elf.little_endian else "big") != int(build_id, 16):
        raise ValueError("the ELF and guest have different build IDs")


def location(elf, address, end, trap_label):
    # The final link has applied all DWARF relocations. Applying them
    # again gives wrong addresses on PSP and Wii U.
    dwarf = elf.get_dwarf_info(relocate_dwarf_sections=False)
    for unit in dwarf.iter_CUs():
        program = dwarf.line_program_for_CU(unit)
        if program is None:
            continue
        previous = None
        for row in program.get_entries():
            current = row.state
            if current is None:
                continue
            if previous and previous.address <= address < current.address:
                site = previous
                # A blockaddress points at the beginning of the trap block.
                # Constant setup instructions can have a DWARF line of zero.
                # Only allow the very next row, in this sequence and function.
                if (not site.line and trap_label and not current.end_sequence
                        and address < current.address < min(end, address + 33)):
                    site = current
                if site.line:
                    index = site.file - (program.header.version < 5)
                    file = program.header.file_entry[index].name.decode("utf-8")
                    return {"file": file, "line": site.line, "column": site.column or 0,
                            "line_pc": site.address}
            previous = None if current.end_sequence else current
    raise ValueError(f"no source row for 0x{address:x}")


def resolve(path, *, delta, anchor, build_id, trap_label=True):
    from elftools.elf.elffile import ELFFile
    with path.open("rb") as stream:
        elf = ELFFile(stream)
        table = elf.get_section_by_name(".symtab")
        if table is None:
            raise ValueError("a development ELF with symbols is required")
        if build_id:
            verify_id(elf, table, build_id)
        base = symbol(table, anchor)["st_value"] if anchor else 0
        address = (base + delta) & 0xFFFFFFFF
        for s in table.iter_symbols():
            if s["st_info"]["type"] != "STT_FUNC":
                continue
            first = s["st_value"]
            if elf["e_machine"] == "EM_ARM":
                first &= ~1
            end = first + s["st_size"]
            if first <= address < end:
                return dict(build_id=build_id, function=s.name, pc=address, offset=address-first,
                            **location(elf, address, end, trap_label))
    raise ValueError(f"unmapped address 0x{address:x}")


def verify(folder, manifest, result):
    expected = manifest["expected_site"]
    site = resolve(folder / "lumen.elf", delta=result["pc_delta"], anchor=expected["anchor"],
                   build_id=manifest["id"])
    if (Path(site["file"]).name, site["line"]) != (expected["file"], expected["line"]):
        raise ValueError(f"expected {expected}, resolved {site}")
    return site


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("elf", type=Path)
    parser.add_argument("--pc", type=lambda n: int(n, 0), required=True)
    parser.add_argument("--base", type=lambda n: int(n, 0), default=0,
                        help="runtime address of the anchor or relocation bias")
    parser.add_argument("--anchor", help="ELF symbol corresponding to --base")
    parser.add_argument("--id", help="hexadecimal build ID reported by the fixture")
    parser.add_argument("--trap-label", action="store_true", help="PC is a trap block address")
    args = parser.parse_args()
    site = resolve(args.elf, delta=args.pc - args.base, anchor=args.anchor,
                   build_id=args.id, trap_label=args.trap_label)
    print(json.dumps(site, indent=2))


if __name__ == "__main__":
    main()
