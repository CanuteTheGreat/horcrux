"""Guest shell commands that wait on `pgrep -f PATTERN` run inside `sh -c "<command>"`,
so an unbracketed pattern matches that shell's own command line and the wait never ends
(it always ran to its full timeout). Every alternative must be bracketed ('[e]maint')."""
import pathlib
import re
import unittest

HERE = pathlib.Path(__file__).resolve().parent.parent


class PgrepSelfMatch(unittest.TestCase):
    def test_wait_loops_bracket_their_patterns(self):
        bad = []
        for path in sorted(HERE.glob("*.py")):
            for n, line in enumerate(path.read_text().splitlines(), 1):
                for m in re.finditer(r"!\s*pgrep -f '([^']+)'", line):
                    for alt in m.group(1).split("|"):
                        if not alt.startswith("["):
                            bad.append(f"{path.name}:{n}: {alt}")
        self.assertEqual(bad, [], "unbracketed pgrep -f wait pattern (matches its own shell)")


if __name__ == "__main__":
    unittest.main()
