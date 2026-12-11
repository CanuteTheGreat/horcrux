"""build.sh TAG must not rely on $$ alone: concurrent CI jobs run in separate PID namespaces on one host docker and both got the same PID
(run 45086: horcrux-live-9668 twice -> the sibling's `docker rm -f $TAG-asm` SIGKILLed the other assembly (rc 137) and its image cleanup removed the other's -tools image)."""
import os
import re
import unittest

BUILD = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "build.sh")
SRC = open(BUILD).read() if os.path.exists(BUILD) else ""   # common/ is synced into other repos with their own build.sh


class BuildTag(unittest.TestCase):
    @unittest.skipUnless(SRC, "no ../../build.sh")
    def test_tag_has_random_component(self):
        m = re.search(r"^TAG=.*$", SRC, re.M)
        self.assertTrue(m, "TAG= line missing")
        self.assertIn("$$", m.group(0))
        self.assertIn("/dev/urandom", m.group(0), "TAG must include a random suffix, not only $$")


if __name__ == "__main__":
    unittest.main()
