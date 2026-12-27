# Recover a VM disk without creating a guest

Use `horcrux-archive` from `sys-apps/horcrux-backup` on a machine with read access to a trusted Horcrux backup. The manager can be offline. Run as an ordinary user with write access to the destination directory.

```sh
horcrux-archive disk /backup/guest.tar.zst /recovery/guest.qcow2 --disk 0
qemu-img check /recovery/guest.qcow2
```

Disk numbers start at zero. The result is the standalone qcow2 image stored in the archive. The command verifies the recorded size and SHA-256 before publishing a new file. It refuses existing paths, including devices. Use a filesystem that supports hard links and has room for the recovered image.

For a deduplicated backup, pass its `.hxidx` file and keep the adjacent `.hxchunks` directory in place. Plain tar and gzip also work. Zstandard and LZO require `zstd` and `lzop`, respectively. Checksums detect damage but cannot authenticate an untrusted backup.
