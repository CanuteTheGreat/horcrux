#!/usr/bin/env python3
"""Write the three Portage files the Ceph install writes (crates/horcrux-api-handlers/src/handlers/ceph_install.rs) into a directory, for tests that plan the install.
   ceph-pins.py OUTDIR [RELEASE=21]  ->  OUTDIR/use  OUTDIR/mask  OUTDIR/kw   (same text as use_pin() and pins(), amd64)
Read from the Rust source on purpose: the plan checked is the plan the product runs."""
import re
import sys
from pathlib import Path

SRC = Path(__file__).resolve().parents[1] / "crates/horcrux-api-handlers/src/handlers/ceph_install.rs"


def main(out, rel):
    t = SRC.read_text()
    body = t.split("pub fn use_pin() -> String {")[1].split("\n}\n")[0]
    lines = re.findall(r'^\s*(dev-libs/[^\\]+|sci-libs/[^\\]+|\{QEMU_ATOM\} [^\\"]+)\\n', body, re.M)
    use = "\n".join(l.replace("{QEMU_ATOM}", "app-emulation/qemu") for l in lines) + "\n"
    fmt = re.search(r'FMT_MASK: &str = "([^"]+)"', t).group(1)
    qk = re.search(r'QEMU_KEYWORD_ATOM: &str = "([^"]+)"', t).group(1)
    r = int(rel)
    d = Path(out)
    d.mkdir(parents=True, exist_ok=True)
    (d / "use").write_text(use)
    (d / "mask").write_text(f"<sys-cluster/ceph-{r}\n>=sys-cluster/ceph-{r + 1}\n{fmt}\n")
    (d / "kw").write_text(f"{qk} ~amd64\n=sys-cluster/ceph-{r}* ~amd64\n")
    if len(lines) < 3:
        sys.exit(f"ceph-pins: use_pin() has {len(lines)} lines, expected boost, openblas and qemu")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else "21")
