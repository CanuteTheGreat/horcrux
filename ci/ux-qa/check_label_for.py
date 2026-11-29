#!/usr/bin/env python3
"""Static gate: every <label> in the UI source names exactly one control.

A <label> needs for=<the control's id> or must wrap its control; a caption over several controls (a list of checkboxes,
a radio group, a section with an Add button) is <span class="group-label" id=X> on a role="group" aria-labelledby=X box.
The UX crawl's `orphan-label` check sees only what the nav pages render; most forms live in dialogs, so this reads the
view! source instead.  usage: check_label_for.py [UI_SRC_DIR]   (exit 1 on findings)
"""
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
DEFAULT = os.path.join(HERE, "..", "..", "horcrux-api", "horcrux-ui", "src")
LABEL = re.compile(r"<label\b([^>]*?)>(.*?)</label>", re.S)
CONTROL = re.compile(r"<(input|select|textarea)\b|<[A-Z]\w*")  # a component inside the label renders the control


def findings(src):
    out = []
    for dp, _d, fs in os.walk(src):
        for f in sorted(fs):
            if not f.endswith(".rs"):
                continue
            p = os.path.join(dp, f)
            s = open(p, encoding="utf-8").read()
            for m in LABEL.finditer(s):
                attrs, body = m.group(1), m.group(2)
                if re.search(r"\bfor=", attrs) or CONTROL.search(body):
                    continue
                line = s.count("\n", 0, m.start()) + 1
                text = re.sub(r"\s+", " ", body).strip()[:50]
                out.append(f"{os.path.relpath(p, src)}:{line}: <label>{text}</label> names no control")
    return out


def main():
    src = sys.argv[1] if len(sys.argv) > 1 else DEFAULT
    bad = findings(src)
    for b in bad:
        print(b)
    if bad:
        print(f"{len(bad)} label(s) tied to no control: add for=<id> (and the id on the field), wrap the field, or use "
              f"span.group-label for a group caption (docs/design/ui-system.md, Field captions)")
        return 1
    print("check_label_for: every <label> names a control")
    return 0


if __name__ == "__main__":
    sys.exit(main())
