# Recover a VM disk without creating a guest

Use `horcrux-archive` from `sys-apps/horcrux-backup` on a machine with read access to a trusted Horcrux backup. The manager can be offline. Run as an ordinary user with write access to the destination directory.

```sh
horcrux-archive disk /backup/guest.tar.zst /recovery/guest.qcow2 --disk 0
qemu-img check /recovery/guest.qcow2
```

Disk numbers start at zero. The result is the standalone qcow2 image stored in the archive. The command verifies the recorded size and SHA-256 before publishing a new file. It refuses existing paths, including devices. Use a filesystem that supports hard links and has room for the recovered image.

For a deduplicated backup, pass its `.hxidx` file and keep the adjacent `.hxchunks` directory in place. Plain tar and gzip also work. Zstandard and LZO require `zstd` and `lzop`, respectively. Checksums detect damage but cannot authenticate an untrusted backup.

## Restore selected files

```sh
horcrux-archive restore guest.hxidx /recovery/disks --pattern 'disk-*.qcow2'
horcrux-archive restore container.tar.zst /recovery/docs --rootfs --pattern 'docs/*.txt'
```

The destination must be new. Without filters, restore writes all payloads,
including container archives and any saved inspect data. Repeat `--pattern`
to match any of several shell globs against full relative paths. A star can
match slashes. Quote patterns to keep the shell from expanding them.

With `--rootfs`, the command verifies and stages the container's entire
`rootfs.tar` before copying matching regular files. Allow room for both.
It skips links and special files, creates private output and does not apply
archived ownership or modes. It does not mount guest images. An unmatched
pattern set fails and leaves the destination absent.
