#!/usr/bin/env python3
"""Compiler scaling benchmark: generate programs at doubling sizes and
time `vantac check`, reporting the time ratio per doubling.

A linear compiler phase gives a ratio near 2x per doubling; a
quadratic phase gives ~4x. This catches compile-time regressions
that fixed-size runtime benchmarks cannot see.

Usage:
    python3 benchmarks/compile_scaling.py [--vantac PATH] [--max N]

Shapes: many locals in one function, sequential ifs (many blocks),
distinct string literals. Each shape is checked at -O0 (front end +
MIR lowering) and -O1 (full optimizer).
"""

import argparse
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def gen_locals(n: int) -> str:
    lines = ["fn main() -> i64 {"]
    lines += [f"    let v{i} = {i};" for i in range(n)]
    lines.append(f"    return v{n - 1};")
    lines.append("}")
    return "\n".join(lines)


def gen_ifs(n: int) -> str:
    lines = ["fn main() -> i64 {", "    let mut s = 0;"]
    lines += [f"    if s < {i + 1} {{ s = s + 1; }}" for i in range(n)]
    lines.append("    return s;")
    lines.append("}")
    return "\n".join(lines)


def gen_strings(n: int) -> str:
    lines = ["fn main() -> i64 {"]
    lines += [f'    let s{i} = "literal number {i}";' for i in range(n)]
    lines.append("    return 0;")
    lines.append("}")
    return "\n".join(lines)


SHAPES = {
    "locals": (gen_locals, [1000, 2000, 4000, 8000, 16000]),
    "ifs": (gen_ifs, [100, 200, 400, 800]),
    "strings": (gen_strings, [1000, 2000, 4000, 8000]),
}


def time_check(vantac: str, path: Path, opt: str) -> float:
    best = float("inf")
    for _ in range(3):
        start = time.perf_counter()
        result = subprocess.run(
            [vantac, "check", opt, str(path)],
            capture_output=True,
            text=True,
        )
        elapsed = time.perf_counter() - start
        if result.returncode != 0:
            print(result.stdout, result.stderr, file=sys.stderr)
            raise SystemExit(f"vantac check failed for {path} at {opt}")
        best = min(best, elapsed)
    return best


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--vantac", default="target/release/vantac")
    parser.add_argument(
        "--max",
        type=int,
        default=None,
        help="cap the largest size per shape (for a quick run)",
    )
    args = parser.parse_args()

    with tempfile.TemporaryDirectory() as tmp:
        for name, (gen, sizes) in SHAPES.items():
            if args.max is not None:
                sizes = [s for s in sizes if s <= args.max] or sizes[:1]
            for opt in ("-O0", "-O1"):
                prev = None
                row = []
                for n in sizes:
                    path = Path(tmp) / f"{name}{n}.va"
                    path.write_text(gen(n))
                    elapsed = time_check(args.vantac, path, opt)
                    ratio = f" ({elapsed / prev:.2f}x)" if prev else ""
                    row.append(f"n={n}: {elapsed:.3f}s{ratio}")
                    prev = elapsed
                print(f"{name:8s} {opt}: " + "  ".join(row))


if __name__ == "__main__":
    main()
