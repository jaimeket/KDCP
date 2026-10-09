#!/usr/bin/env python3
"""Per-source-line profile from a samply recording (macOS).

Usage:
  CARGO_PROFILE_RELEASE_DEBUG=line-tables-only cargo build --release -p kdcp-testkit --example bench_t1
  samply record --save-only --unstable-presymbolicate -r 4000 -o /tmp/p.json.gz ./target/release/examples/bench_t1 --media …
  dsymutil target/release/examples/bench_t1 -o /tmp/bench_t1.dSYM
  scripts/profile_lines.py /tmp/p.json.gz /tmp/bench_t1.dSYM/Contents/Resources/DWARF/bench_t1 [focus.rs]

Prints the hottest innermost source lines and, for each sample, the outermost line inside
`focus.rs` (default fast.rs), so inlined MQ calls are charged to the Tier-1 line that made them.
"""
import collections
import gzip
import json
import subprocess
import sys

profile, dwarf = sys.argv[1], sys.argv[2]
focus = sys.argv[3] if len(sys.argv) > 3 else "fast.rs"
d = json.load(gzip.open(profile))
th = max(d["threads"], key=lambda t: len(t["samples"]["stack"]))
st, ft = th["stackTable"], th["frameTable"]
hist = collections.Counter()
for s in th["samples"]["stack"]:
    if s is not None:
        hist[ft["address"][st["frame"][s]]] += 1
total = sum(hist.values())
inner, outer = collections.Counter(), collections.Counter()
for addr, n in hist.most_common(400):
    out = subprocess.run(
        ["atos", "-i", "-o", dwarf, "-l", "0x100000000", hex(0x100000000 + addr)],
        capture_output=True, text=True,
    ).stdout
    locs = [l[l.rfind("(") + 1 : -1] for l in out.splitlines() if l.strip()]
    if not locs:
        inner["?"] += n
        outer["?"] += n
        continue
    inner[locs[0]] += n
    in_focus = [l for l in locs if l.startswith(focus)]
    outer[in_focus[-1] if in_focus else locs[-1]] += n
print(f"{total} samples")
print("== innermost line")
for k, v in inner.most_common(25):
    print(f"{v * 100 / total:5.1f}% {k}")
print(f"== outermost {focus} line")
for k, v in outer.most_common(30):
    print(f"{v * 100 / total:5.1f}% {k}")
