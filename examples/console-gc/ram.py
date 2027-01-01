"""Check linked 32-bit images against a single contiguous RAM budget."""
import argparse
import json
from pathlib import Path
import sys

import baseline


def footprint(sections, *, heap, stack, reserved, budget):
    """Count alignment gaps and zero-fill once. All other arguments are additional bytes."""
    if not sections or budget <= 0 or min(heap, stack, reserved) < 0:
        raise ValueError("expected allocated sections, a positive budget and nonnegative sizes")
    start = min(s["address"] for s in sections)
    end = max(s["address"] + s["bytes"] for s in sections)
    image = end - start
    if start < 0 or end > 1 << 32 or image <= 0:
        raise ValueError("invalid 32-bit image span")
    total = image + heap + stack + reserved
    return {"image": image, "heap": heap, "stack": stack, "reserved": reserved,
            "total": total, "budget": budget, "remaining": budget - total}


def probes(folder, measurements, *, reserved, budget):
    report = {}
    for name in ("probe", "scene", "arena"):
        data = measurements[name]
        # The fixed arena is already in .bss. The host hooks reserve their
        # arena outside the ELF. peak_requested is a subset of that space.
        external = name != "arena"
        if external:
            if not 0 <= data["peak_requested"] <= data["arena"]:
                raise ValueError(f"{name}: allocator peak outside the arena")
        elif data["bss"] < data["arena"]:
            raise ValueError("fixed arena missing from .bss")
        image = baseline.sections(folder / f"{name}.elf", linked=True)
        if not external and image["sizes"]["bss"] != data["bss"]:
            raise ValueError("wrong ELF for fixed arena measurement")
        report[name] = footprint(image["sections"], heap=data["arena"] if external else 0,
                                 stack=data["stack_touched"], reserved=reserved, budget=budget)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--elf", type=Path, help="linked ELF with all allocated sections in RAM")
    source.add_argument("--probes", type=Path, help="check.py --client CPU report beside its ELFs")
    parser.add_argument("--budget", type=int, required=True, help="available RAM in bytes")
    parser.add_argument("--heap", type=int, help="additional heap bytes outside the ELF")
    parser.add_argument("--stack", type=int, help="additional stack bytes outside the ELF")
    parser.add_argument("--reserved", type=int, default=0, help="other residents, buffers and safety margin")
    args = parser.parse_args()
    if args.probes:
        if args.heap is not None or args.stack is not None:
            parser.error("--probes takes arena and stack sizes from the CPU report")
        report = probes(args.probes.parent, baseline.read(args.probes)["probes"],
                        reserved=args.reserved, budget=args.budget)
    else:
        if args.heap is None or args.stack is None:
            parser.error("--elf requires --heap and --stack, use zero for space already in the image")
        image = baseline.sections(args.elf, linked=True)
        report = {args.elf.name: footprint(image["sections"], heap=args.heap, stack=args.stack,
                                           reserved=args.reserved, budget=args.budget)}
    print(json.dumps(report, indent=2))
    return int(any(row["remaining"] < 0 for row in report.values()))


if __name__ == "__main__":
    sys.exit(main())
