import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import check_load_errors as c  # noqa: E402

SWALLOW = """
fn a() {
    spawn_local(async move {
        if let Ok(v) = api::get_vms().await {
            set_vms.set(v);
        }
    });
}
"""
HANDLED = """
fn a() {
    if let Ok(v) = api::get_vms().await {
        set_vms.set(v);
    } else {
        set_error.set(Some("x".into()));
    }
    match api::get_users().await {
        Ok(u) => set_users.set(u),
        Err(e) => set_error.set(Some(e.message)),
    }
    // load-optional: a picker that keeps its default
    if let Ok(r) = api::fetch_json::<Realms>("/auth/realms").await {
        set_realms.set(r);
    }
    if let Ok(resp) = request.send().await {
        x(resp);
    }
}
"""


class LoadErrorGate(unittest.TestCase):
    def test_swallowed_load_is_found(self):
        self.assertEqual(c.swallowed(SWALLOW), [4])

    def test_else_match_and_marker_pass(self):
        self.assertEqual(c.swallowed(HANDLED), [])

    def test_baseline_ratchet(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "pages"))
            open(os.path.join(d, "pages", "x.rs"), "w").write(SWALLOW)
            found = c.scan(d)
            self.assertEqual(found, {"pages/x.rs": [4]})
            errors, stale = c.check(found, {})
            self.assertEqual(len(errors), 1)
            self.assertEqual(c.check(found, {"pages/x.rs": 1}), ([], []))
            errors, stale = c.check(found, {"pages/x.rs": 2, "pages/gone.rs": 1})
            self.assertEqual((errors, len(stale)), ([], 2))

    def test_repo_tree_is_clean(self):
        self.assertEqual(c.main([]), 0)


if __name__ == "__main__":
    unittest.main()
