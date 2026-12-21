#!/usr/bin/env python3
"""Tests of scripts/gui-targets.py: python3 -I scripts/tests/gui-targets-test.py"""

import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
SCRIPT = os.path.join(REPO, "scripts", "gui-targets.py")
_spec = importlib.util.spec_from_file_location("targets", SCRIPT)
targets = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(targets)

FILE = (
    "# gogo-gui targets 3\n"
    "page\tButton\tLibrary\t8\t120\t208\t40\tselected\n"
    "page\tTab\tBuilds\t300\t260\t80\t32\t\n"
    "page\tButton\tPull\t360\t310\t60\t30\t\n"
    "page\tButton\tPull\t360\t610\t60\t30\tdisabled\n"
    "page\tButton\tAccount: player-one\t8\t740\t208\t48\t\n"
    "dialog\tButton\tCancel\t500\t500\t100\t40\tfocused,modal\n"
    "page\tLabel\tSlot [1]\t8\t800\t100\t20\t\n"
    "page\tLabel\tOne\u2028line\t8\t830\t100\t20\t\n"
    "broken line\n"
    "page\tButton\tBad box\tx\t1\t1\t1\t\n"
)

# The exact lines of the Rust test lines_are_zoomed_cut_by_scrolling_and_hold_no_values
# (crates/gogo-gui/src/targets.rs), behind the writer's "# gogo-gui targets N" header.
# Pasted by hand: a change to the writer's format shows up there first.
WRITER = (
    "# gogo-gui targets 1\n"
    "page\tScrollView\tList\t0\t0\t200\t100\t\n"
    "page\tButton\tShown\t20\t20\t40\t20\tselected\n"
    "page\tButton\tHalf\t20\t80\t40\t20\tdisabled\n"
    "dialog\tTextInput\tToken\t240\t0\t80\t20\tfocused\n"
)


class Parse(unittest.TestCase):
    def test_reads_what_the_writer_writes(self):
        got = targets.parse(WRITER)
        self.assertEqual(len(got), 4)
        self.assertEqual(
            (got[1].layer, got[1].role, got[1].name, got[1].flags),
            ("page", "Button", "Shown", {"selected"}),
        )
        self.assertEqual(got[2].flags, {"disabled"})
        field = targets.pick(got, "TextInput", "Token", layer="dialog", flag="focused")
        self.assertEqual(field.centre(), (280, 10))

    def test_lines_and_flags(self):
        got = targets.parse(FILE)
        self.assertEqual([t.name for t in got][:3], ["Library", "Builds", "Pull"])
        self.assertEqual(len(got), 8, "the comment and the broken lines are skipped")
        self.assertEqual(got[0].flags, {"selected"})
        self.assertEqual(got[1].flags, set())
        self.assertEqual(got[5].flags, {"focused", "modal"})

    def test_only_newline_ends_a_line(self):
        got = targets.parse(FILE)
        self.assertEqual(got[7].name, "One\u2028line")
        self.assertEqual(got[7].y, 830)

    def test_centre_is_rounded(self):
        (lib,) = targets.matches(targets.parse(FILE), "Button", "Library")
        self.assertEqual(lib.centre(), (112, 140))


class Pick(unittest.TestCase):
    def setUp(self):
        self.all = targets.parse(FILE)

    def test_by_role_and_name(self):
        self.assertEqual(targets.pick(self.all, "Tab", "Builds").x, 300)
        self.assertIsNone(targets.pick(self.all, "Button", "Builds"), "role counts")

    def test_exact_by_default(self):
        self.assertEqual(targets.pick(self.all, "Label", "Slot [1]").y, 800)
        self.assertIsNone(targets.pick(self.all, "Label", "Slot 1"), "[1] is no pattern")
        self.assertIsNone(targets.pick(self.all, "*", "Account: *"), "* is no pattern")
        self.assertIsNone(targets.pick(self.all, "Button", "Account"))

    def test_glob(self):
        self.assertEqual(targets.pick(self.all, "*", "Account: *", glob=True).y, 740)
        # As a pattern, [1] is a set: it is why names are exact unless asked.
        self.assertIsNone(targets.pick(self.all, "Label", "Slot [1]", glob=True))
        self.assertEqual(targets.pick(self.all, "Label", "Slot [[]1]", glob=True).y, 800)

    def test_nth_in_reading_order(self):
        self.assertEqual(targets.pick(self.all, "Button", "Pull").y, 310)
        self.assertEqual(targets.pick(self.all, "Button", "Pull", nth=2).y, 610)
        self.assertIsNone(targets.pick(self.all, "Button", "Pull", nth=3))
        self.assertIsNone(targets.pick(self.all, "Button", "Pull", nth=0))

    def test_layer_and_flag(self):
        self.assertIsNone(targets.pick(self.all, "Button", "Cancel", layer="page"))
        self.assertEqual(targets.pick(self.all, "Button", "Cancel", layer="dialog").x, 500)
        self.assertEqual(targets.pick(self.all, "Button", "Pull", flag="disabled").y, 610)


class Find(unittest.TestCase):
    def run_find(self, *args, text=FILE):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "targets.tsv")
            if text is not None:
                with open(path, "w", encoding="utf-8") as f:
                    f.write(text)
            return subprocess.run(
                [sys.executable, "-I", SCRIPT, "find", path, *args],
                capture_output=True,
                text=True,
                check=False,
            )

    def test_prints_the_centre(self):
        r = self.run_find("Tab", "Builds")
        self.assertEqual((r.returncode, r.stdout), (0, "340 276\n"), r.stderr)

    def test_glob_flag(self):
        r = self.run_find("Button", "Account: *", "--glob")
        self.assertEqual((r.returncode, r.stdout), (0, "112 764\n"), r.stderr)
        r = self.run_find("Button", "Account: *", "--timeout", "0.2")
        self.assertEqual(r.returncode, 1)

    def test_missing_lists_what_was_there(self):
        r = self.run_find("Button", "Nowhere", "--timeout", "0.2")
        self.assertEqual(r.returncode, 1)
        self.assertIn("no Button 'Nowhere'", r.stderr)
        self.assertIn("page Button 'Library' [selected]", r.stderr)

    def test_no_file_yet(self):
        r = self.run_find("Button", "Library", "--timeout", "0.2", text=None)
        self.assertEqual(r.returncode, 1)
        self.assertIn("nothing", r.stderr)


if __name__ == "__main__":
    unittest.main()
