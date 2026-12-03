#!/usr/bin/env python3
"""Finds a control of gogo-gui's presented frame by name, for scripts/gui-headless.sh.

A fixture build run with GOGO_GUI_TARGETS=<file> rewrites <file> after every presented
frame that changed what a screen reader would get: one line per named node,

    layer<TAB>role<TAB>name<TAB>x<TAB>y<TAB>w<TAB>h<TAB>flags

with the box in window logical px (what `swaymsg seat - cursor set` takes) and the flags
a comma list of disabled, toggled, selected, focused and modal.

    gui-targets.py find FILE ROLE NAME [--glob] [--layer KIND] [--nth N] [--flag F]
                                       [--timeout S]

waits until a node matches and prints its centre as `x y`. ROLE and NAME match
exactly; with --glob they are shell-style patterns (`Hold to *`, `*`). With --nth, the
Nth match in reading order (1-based). With --flag, only nodes with that flag. Gives up
after --timeout seconds (default 10), printing what the latest file did list.

Run with `python3 -I`.
"""

import argparse
import fnmatch
import sys
import time


class Target:
    __slots__ = ("layer", "role", "name", "x", "y", "w", "h", "flags")

    def __init__(self, layer, role, name, x, y, w, h, flags):
        self.layer, self.role, self.name = layer, role, name
        self.x, self.y, self.w, self.h = x, y, w, h
        self.flags = flags

    def centre(self):
        return round(self.x + self.w / 2), round(self.y + self.h / 2)

    def __str__(self):
        flags = f" [{','.join(sorted(self.flags))}]" if self.flags else ""
        return f"{self.layer} {self.role} {self.name!r}{flags}"


def parse(text):
    """The targets of a file's text. A line that does not parse is skipped."""
    out = []
    # Only the writer's line ends: a name may hold other line separators.
    for line in text.split("\n"):
        if not line or line.startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) != 8:
            continue
        layer, role, name, *box, flags = parts
        try:
            x, y, w, h = (float(v) for v in box)
        except ValueError:
            continue
        out.append(Target(layer, role, name, x, y, w, h, set(filter(None, flags.split(",")))))
    return out


def matches(targets, role, name, layer=None, flag=None, glob=False):
    same = fnmatch.fnmatchcase if glob else str.__eq__
    return [
        t
        for t in targets
        if same(t.role, role)
        and same(t.name, name)
        and (layer is None or t.layer == layer)
        and (flag is None or flag in t.flags)
    ]


def pick(targets, role, name, layer=None, flag=None, nth=1, glob=False):
    found = matches(targets, role, name, layer, flag, glob)
    return found[nth - 1] if 0 < nth <= len(found) else None


def read(path):
    try:
        with open(path, encoding="utf-8") as f:
            return f.read()
    except FileNotFoundError:
        return ""


def find(args):
    deadline = time.monotonic() + args.timeout
    while True:
        targets = parse(read(args.file))
        hit = pick(targets, args.role, args.name, args.layer, args.flag, args.nth, args.glob)
        if hit is not None:
            print(*hit.centre())
            return 0
        if time.monotonic() >= deadline:
            want = f"{args.role} {args.name!r}"
            if args.layer:
                want += f" on a {args.layer} layer"
            if args.flag:
                want += f" with {args.flag}"
            if args.nth != 1:
                want += f" (match {args.nth})"
            print(f"gui-targets: no {want} after {args.timeout} s; the frame lists:", file=sys.stderr)
            for t in targets:
                print(f"  {t}", file=sys.stderr)
            if not targets:
                print("  nothing", file=sys.stderr)
            return 1
        time.sleep(0.1)


def main(argv):
    parser = argparse.ArgumentParser(prog="gui-targets.py")
    sub = parser.add_subparsers(dest="command", required=True)
    f = sub.add_parser("find")
    f.add_argument("file")
    f.add_argument("role")
    f.add_argument("name")
    f.add_argument("--glob", action="store_true")
    f.add_argument("--layer")
    f.add_argument("--flag")
    f.add_argument("--nth", type=int, default=1)
    f.add_argument("--timeout", type=float, default=10.0)
    args = parser.parse_args(argv)
    return find(args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
