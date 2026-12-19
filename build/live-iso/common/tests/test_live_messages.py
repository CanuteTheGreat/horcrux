"""installer-qa: text the live system shows a tired admin must be true and typeable on a bare console.
Found by the tired-sysadmin QA run (2026-12-18): the live banner told the admin to sign in as 'admin' after installing, but the installer
rejects 'admin' as a reserved name (the admin would hunt for an account that does not exist), and the abort / live-persist messages told the
admin to run 'live-installer' inside single quotes, the key a real user could not type reliably on the console."""
import os
import re
import unittest

COMMON = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LIVEISO = os.path.dirname(COMMON)
FILES = [os.path.join(COMMON, "overlay/usr/lib/live-installer/liveinst/app.py"), os.path.join(COMMON, "overlay/usr/bin/live-persist"),
         os.path.join(COMMON, "overlay/usr/lib/live-installer/liveinst/consolemenu.py")]
MOTDS = [os.path.join(r, f) for base in (COMMON, os.path.join(LIVEISO, "project")) for r, _, fs in os.walk(base) for f in fs if f == "live-motd"]


class LiveMessages(unittest.TestCase):
    def test_motd_does_not_name_the_reserved_admin_user(self):
        for p in MOTDS:
            t = open(p).read()
            self.assertNotRegex(t, r"(?i)\buser:\s*admin\b", f"{p}: the installer rejects 'admin' as reserved; do not tell the admin to log in as it")

    def test_live_messages_have_no_single_quoted_commands(self):
        for p in FILES:
            for n, line in enumerate(open(p), 1):
                if re.search(r"(?i)\b(?:run|type) '[a-z][a-z -]*'", line):
                    self.fail(f"{p}:{n}: user-facing text asks the admin to type a command inside single quotes: {line.strip()}")


if __name__ == "__main__":
    unittest.main()
