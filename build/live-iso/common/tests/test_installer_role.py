"""Installer option: host security role (Occlumency). Offered only by a profile with occlumency_role, needs ZFS, writes only the request
(role.toml + first-boot hook) and never changes anything else; the apply happens on the first boot (`horcrux role apply --fresh-install --emerge`)."""
import os
import sys
import tempfile
import textwrap
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer"))
from liveinst import stages as ST  # noqa: E402
from liveinst import system as S  # noqa: E402

PROFILE = {"name": "horcrux", "title": "Horcrux", "filesystems": ["zfs", "xfs", "ext4"], "swap_mb": 0, "network_mode": "management",
           "services": ["horcrux-api", "dhcpcd", "sshd"], "services_optional": [], "web_scheme": "https", "web_port": 443,
           "default_hostname": "h.localdomain", "web_auth": "pam", "occlumency_role": True}
OTHER = dict(PROFILE, name="patronus", occlumency_role=False)


def ctx(profile=PROFILE, **cfg):
    c = S.default_config(profile)
    c.update(cfg)
    return ST.Ctx(profile, c, efi=True, ram_mb=8192)


class RoleStage(unittest.TestCase):
    def test_offered_only_by_a_profile_that_sets_it(self):
        self.assertTrue(ST.BY_ID["role"].applies(ctx()))
        self.assertFalse(ST.BY_ID["role"].applies(ctx(OTHER)))
        self.assertFalse(ST.BY_ID["role"].applies(ctx(install_type="desktop")))

    def test_default_is_server_and_changes_nothing(self):
        x = ctx()
        self.assertEqual(x.c["role"], "server")
        self.assertEqual(ST.BY_ID["role"].plan(x), ["Role: server (default)"])

    def test_in_the_apply_order_after_hardening(self):
        self.assertLess(ST.APPLY_ORDER.index("hardening"), ST.APPLY_ORDER.index("role"))
        self.assertLess(ST.APPLY_ORDER.index("role"), ST.APPLY_ORDER.index("kernel"))
        self.assertIn("role", [sid for sid, _ in ST.full_plan(ctx())])
        self.assertNotIn("role", [sid for sid, _ in ST.full_plan(ctx(OTHER))])

    def test_occlumency_needs_zfs(self):
        st = ST.BY_ID["role"]
        x = ctx(fs="xfs")
        self.assertIn("ZFS", st.validate(x, {"role": "occlumency"}))
        self.assertIsNone(st.validate(ctx(fs="zfs"), {"role": "occlumency"}))
        self.assertIsNone(st.validate(x, {"role": "server"}))

    def test_commit_and_plan_state_the_network_consequence_and_the_isolation_statement(self):
        x = ctx(fs="zfs")
        ST.BY_ID["role"].commit(x, {"role": "occlumency", "occ_net": True})
        text = " | ".join(ST.BY_ID["role"].plan(x))
        self.assertIn("isolation statement", text.lower())
        self.assertIn("host kernel in TCB", text)
        self.assertIn("no network of its own", text)
        ST.BY_ID["role"].commit(x, {"role": "occlumency", "occ_net": False})
        self.assertIn("stay with the host", " | ".join(ST.BY_ID["role"].plan(x)))
        ST.BY_ID["role"].commit(x, {"role": "server", "occ_net": True})
        self.assertFalse(x.c["role_accept_network_loss"])


class AnswerFile(unittest.TestCase):
    def cfg(self, text, profile=PROFILE):
        with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as f:
            f.write(textwrap.dedent(text))
        try:
            return S.config_from_answers(profile, f.name)
        finally:
            os.unlink(f.name)

    def test_role_table(self):
        c = self.cfg('[role]\nname = "occlumency"\naccept_network_loss = true\nhost_owned = ["0000:00:1f.6"]\n')
        self.assertEqual((c["role"], c["role_accept_network_loss"], c["role_host_owned"]), ("occlumency", True, ["0000:00:1f.6"]))

    def test_no_role_table_is_server(self):
        self.assertEqual(self.cfg('[global]\nhostname = "a.example.com"\n')["role"], "server")

    def test_refused_where_the_product_does_not_offer_it_or_the_name_is_wrong(self):
        with self.assertRaises(S.InstallError):
            self.cfg('[role]\nname = "occlumency"\n', OTHER)
        with self.assertRaises(S.InstallError):
            self.cfg('[role]\nname = "qubes"\n')


class Written(unittest.TestCase):
    def installer(self, **cfg):
        c = S.default_config(PROFILE)
        c.update(cfg)
        inst = S.Installer(PROFILE, c, lambda line: None, lambda p, n: None)
        inst.target = tempfile.mkdtemp()
        return inst

    def test_server_writes_nothing(self):
        i = self.installer()
        i.cfg_role()
        self.assertFalse(os.path.exists(os.path.join(i.target, "etc/horcrux/role.toml")))
        self.assertFalse(os.path.exists(os.path.join(i.target, "usr/libexec/horcrux-firstboot.d/50-occlumency-role")))

    def test_occlumency_writes_the_request_and_the_hook(self):
        i = self.installer(fs="zfs", role="occlumency", role_accept_network_loss=True, role_host_owned=["0000:00:1f.6"])
        i.cfg_role()
        t = open(os.path.join(i.target, "etc/horcrux/role.toml")).read()
        self.assertIn('role = "occlumency"', t)
        self.assertIn('source = "installer"', t)
        self.assertIn("accept_network_loss = true", t)
        self.assertIn('host_owned = ["0000:00:1f.6"]', t)
        self.assertIn("lock_modules = false", t)
        hook = os.path.join(i.target, "usr/libexec/horcrux-firstboot.d/50-occlumency-role")
        self.assertTrue(os.access(hook, os.X_OK))
        body = open(hook).read()
        self.assertIn("horcrux role apply --fresh-install --emerge", body)
        self.assertIn("role-applied", body)

    def test_occlumency_on_xfs_is_refused(self):
        with self.assertRaises(S.InstallError):
            self.installer(fs="xfs", role="occlumency").cfg_role()

    def test_the_hook_is_valid_shell(self):
        import subprocess
        r = subprocess.run(["sh", "-n"], input=S.FIRSTBOOT_ROLE_HOOK.encode(), capture_output=True)
        self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()
