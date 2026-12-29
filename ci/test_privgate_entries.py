#!/usr/bin/env python3
"""PRIVILEGES.d: one entry per file is read like a bullet of PRIVILEGES.md; a bad file is red, never ignored (2026-12-29)."""
import os, sys, tempfile, unittest
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import privgate


def tree(files):
    d = tempfile.mkdtemp()
    for rel, text in files.items():
        p = os.path.join(d, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        open(p, "w").write(text)
    return d


class Entries(unittest.TestCase):
    def test_entry_file_and_bullet_both_count(self):
        d = tree({"PRIVILEGES.md": "- a.service | open | runs as root today | lane: x\n",
                  "PRIVILEGES.d/b.service--justified.entry": "b.service | justified | needs CAP_NET_ADMIN | ambient caps only\n"})
        e, p = privgate.parse_privileges(d)
        self.assertEqual([x["glob"] for x in e], ["a.service", "b.service"])
        self.assertEqual(p, [])

    def test_bad_files_are_red(self):
        d = tree({"PRIVILEGES.d/notes.txt": "x\n", "PRIVILEGES.d/c--open.entry": "just prose\n",
                  "PRIVILEGES.d/d--open.entry": "d | open | a real reason here | lane\ne | open | another real reason | lane\n"})
        e, p = privgate.parse_privileges(d)
        self.assertEqual(len(p), 3, p)

    def test_weak_justification_is_red_with_file_label(self):
        d = tree({"PRIVILEGES.d/f--justified.entry": "f | justified | ok | no\n"})
        e, p = privgate.parse_privileges(d)
        self.assertTrue(any(x.startswith("PRIVILEGES.d/f--justified.entry:") for x in p), p)

    def test_render_lists_every_entry(self):
        d = tree({"PRIVILEGES.d/a--open.entry": "a | open | a real reason here | lane\n",
                  "PRIVILEGES.d/b--open.entry": "b | open | another real reason | lane\n"})
        self.assertEqual(privgate.render(d).count("\n- "), 2)

    def test_repo_entries_all_parse(self):
        root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        e, p = privgate.parse_privileges(root)
        self.assertEqual(p, [])
        self.assertGreater(len(e), 100)


if __name__ == "__main__":
    unittest.main()
