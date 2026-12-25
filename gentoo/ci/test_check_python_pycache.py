#!/usr/bin/env python3
"""The stray-bytecode lint (check-python-pycache.py): what it flags, what it accepts, and that the repository itself is clean."""
import importlib.util
import os
import subprocess
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("chk", os.path.join(HERE, "check-python-pycache.py"))
chk = importlib.util.module_from_spec(spec)
spec.loader.exec_module(chk)

EB = "EAPI=8\ninherit python-single-r1\nsrc_install() {\n%s\n}\n"
SETUP = "pkg_setup() {\n\thorcrux_drop_unowned_pyc /usr/lib/x\n}\n"
FUNC = "horcrux_drop_unowned_pyc() {\n\ttrue\n}\n"


class Lint(unittest.TestCase):
    def bad(self, body, extra=""):
        return chk.check_text("x.ebuild", extra + EB % body)

    def test_module_outside_site_packages(self):
        self.assertTrue(self.bad("\tpython_moduleinto /usr/lib/x\n\tpython_domodule x.py"))

    def test_module_in_site_packages_is_fine(self):
        self.assertFalse(self.bad("\tpython_moduleinto .\n\tpython_domodule x"))
        self.assertFalse(self.bad("\tpython_moduleinto /usr/lib/python3.14/site-packages/x\n\tpython_domodule x"))

    def test_plain_doins_of_py_files_ships_no_bytecode(self):
        self.assertFalse(self.bad("\tinsinto /usr/share/x\n\tdoins \"${FILESDIR}\"/a.py"))
        self.assertFalse(self.bad("\texeinto /usr/libexec/x\n\tdoexe helper.py\n\tnewbin a.py a"))

    def test_python_optimize_of_a_custom_directory(self):
        self.assertTrue(self.bad('\tpython_optimize "${ED}/usr/lib/live-installer"'))
        self.assertFalse(self.bad("\tpython_optimize"))
        self.assertFalse(self.bad('\tpython_optimize "${D}$(python_get_sitedir)/proton"'))

    def test_comments_do_not_count(self):
        self.assertFalse(self.bad("\t# python_moduleinto /usr/lib/x\n\ttrue"))

    def test_handled_by_the_call(self):
        self.assertFalse(self.bad("\tpython_moduleinto /usr/lib/x\n\tpython_domodule x.py", FUNC + SETUP))

    def test_handled_by_the_inline_qfile_loop(self):
        t = 'src_install() {\n\tpython_moduleinto /usr/lib/x\n}\npkg_setup() {\n\tfor f in /usr/lib/x/__pycache__/*.pyc; do\n\t\t[[ -z $(qfile -qC "${f}") ]] && rm -f "${f}"\n\tdone\n}\n'
        self.assertEqual(chk.check_text("x.ebuild", t), [])

    def test_the_definition_alone_is_not_handling(self):
        self.assertTrue(self.bad("\tpython_moduleinto /usr/lib/x\n\tpython_domodule x.py", FUNC))

    def test_allow_needs_a_reason(self):
        body = "\tpython_moduleinto /usr/lib/x\n\tpython_domodule x.py"
        self.assertFalse(self.bad(body, "# pyc-lint: allow never merged over a running machine\n"))
        self.assertTrue(self.bad(body, "# pyc-lint: allow\n"))

    def test_repository_is_clean(self):
        r = subprocess.run([sys.executable, os.path.join(HERE, "check-python-pycache.py"), os.path.join(HERE, "..")], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout)


if __name__ == "__main__":
    unittest.main()
