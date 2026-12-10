# hx-packs: offline packs on an existing Horcrux stick

`hx-packs.py` (Python 3, stdlib only; needs `sfdisk`, `sgdisk`, `mke2fs`, `debugfs`, `e2fsck`, `blkid`, `dd`) adds a `HORCRUX-PROFILE`
ext4 partition holding a machine-profile bundle (`profile.toml` + `offline/`) behind the ISO of a stick that is a raw `dd` of the
Horcrux ISO (hybrid GPT) or a `mk-answer-stick.py` stick, without touching the ISO bytes. Targets: a whole-disk image file, or a
`/dev/disk/by-id/` link to a whole removable USB disk <= 128 GB (root; same rules as `tools/answer-stick/write-stick.sh`).

- `make-bundle --payload DIR --out BUNDLE [--profile F] [--iso-build-id ID] [--atoms atoms.json]`: writes `profile.toml` (generic
  default), `offline/`, `PACKS.json`, `PACKS.sha256` (`sha256sum -c` format). Refuses if a package listed in `Packages` is missing or has the wrong SIZE.
- `add --disk T --bundle B [--size-margin MiB (256)] [--fill] [--dry-run] [--iso-size N --iso-sha256 H]`: needs a GPT with an ISO
  partition and only our labels (`HORCRUX_LIVE HORCRUX-ANSWERS HORCRUX-PROFILE EFIBOOT ISO9660`, hybrid names `ISO9660/Appended2/Gap1`).
  Moves the backup GPT to the disk end (`sgdisk -e`), creates (or replaces, in place; only if it is last or the slot fits) the
  partition, builds the ext4 image with `mke2fs -d` (no mount), writes it with `dd conv=fsync`, reads it back, runs `verify`.
  Every other partition and LBA 0 are sha256-hashed before/after; any change fails with `FAILED: EXISTING DATA CHANGED`.
  `--fill` takes all remaining space and runs `mke2fs -E offset=` in place instead of a temp image.
- `verify --disk T`: `e2fsck -fn`, `PACKS.sha256` for every file (debugfs, no mount), Packages index vs files, optional ISO fingerprint.
  Prints `VERIFY-OK <n> files <bytes> bytes` or `VERIFY-FAIL <reason>` (exit 1).
- `remove --disk T`: deletes only the partition named and labelled `HORCRUX-PROFILE`, zeroes its first MiB.
- `iso-hash FILE`: prints `--iso-size N --iso-sha256 H` for an ISO/stick image. The fingerprint masks LBA 1..33 (the primary GPT,
  which any partition add must rewrite); everything else must match.

Exit codes: 0 ok, 1 failure, 3 `REFUSED: ...` (stderr). Tests (no root, sparse images): `python3 -m unittest -v test_hx_packs`.
