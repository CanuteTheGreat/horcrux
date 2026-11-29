#!/usr/bin/env python3
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import check_label_for as clf  # noqa: E402


class LabelFor(unittest.TestCase):
    def run_on(self, code):
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, "page.rs"), "w") as fh:
                fh.write(code)
            return clf.findings(d)

    def test_orphan_label_is_reported(self):
        bad = self.run_on('view! { <div class="form-group"><label>"Name"</label><input id="n"/></div> }')
        self.assertEqual(len(bad), 1, bad)
        self.assertIn('"Name"', bad[0])

    def test_tied_wrapped_and_group_captions_pass(self):
        ok = self.run_on('view! { <label for="n">"Name"</label><input id="n"/>'
                         '<label class="checkbox"><input type="checkbox"/>" On"</label>'
                         '<label for=format!("row-{i}")>"Row"</label>'
                         '<label>"Slider" <Slider/></label>'
                         '<div role="group" aria-labelledby="c"><span class="group-label" id="c">"Targets"</span></div> }')
        self.assertEqual(ok, [])

    def test_the_ui_source_is_clean(self):
        self.assertEqual(clf.findings(clf.DEFAULT), [])


if __name__ == "__main__":
    unittest.main()
