# Image build plan (URGENT (cannot-install): aarch64 installs could not finish)

## server-openrc-aarch64: BUILD - 16 image change(s) waiting
- 24cc969af0 Install from a current weekly image merges only what changed: the installer no longer reinstalls packages the binhost merely rebuilt (--rebuilt-binaries=n: 204 merges to 5 on a fresh image), the image build brings the base to the current tree first, an image-build gate counts what the installer would merge (red above 10), the test log prints the merge progress (N of M)
- fb42fc1e7b live-iso tests: wait for a booting guest on progress, not on fixed seconds (run 63536 aarch64 web-api-health, secure boot installer-up)
- 658b5114fb Installed published image gets today's packages in every vmtest scenario (vmtest/packages.py, needs() = 'package of commit X did not arrive'); the installer rebuilds the eix index after the package update
- e4196cdf1e Console relay as its own unprivileged process: horcrux-relay takes VNC and serial sessions from root horcrux-api, SPICE link replies are size-capped
- d56faa5f85 Package update: up to three binary passes (a new slot appears only after the first)
- 3c1ec8ad6c Package update: plain emerge-webrsync (gemato verifies; the deprecated webrsync-gpg keyring path failed on Patronus)
- 5d86b48ace Package update: step the live clock first (the tree snapshot is named by date)
- 2f528e9fe1 Package update: tree signature check works on Patronus (PORTAGE_GPG_DIR); signing test knows the fresh-install workflow
- f04c79da6e Package update: a file owned by another package is not deleted by the old owner's unmerge
- 7d69210f90 Package update puts back a file the update took away (os-release owned by horcrux-release)
- a2d00cfd4d Offline install without an offline payload skips the machine-profile packages instead of failing; qemu-test: timezone via localtime, detached fallback emerge
- 9d8221e26e Image builds are collected: one weekly build of the changed set; the installer fetches the newest packages
- 68c058965c binhost: GitHub fallback for every binhost repo, without a hand edit
- 7ee45d66c5 installer: enable horcrux-netguard on installed systems; mgmt-redundancy prints the unit's state when it is not active
- 937c3800ec versioning: one source for version, commit, build time and channel; weekly release job; dailies are pre-releases of the next release
- f1b5e9187a live-installer: mount the ESP with -t vfat (mount(8) found no type twice, so vfat was never loaded); the text walk derives Services TABs per product profile

## server-systemd-aarch64: BUILD - 16 image change(s) waiting
- 24cc969af0 Install from a current weekly image merges only what changed: the installer no longer reinstalls packages the binhost merely rebuilt (--rebuilt-binaries=n: 204 merges to 5 on a fresh image), the image build brings the base to the current tree first, an image-build gate counts what the installer would merge (red above 10), the test log prints the merge progress (N of M)
- fb42fc1e7b live-iso tests: wait for a booting guest on progress, not on fixed seconds (run 63536 aarch64 web-api-health, secure boot installer-up)
- 658b5114fb Installed published image gets today's packages in every vmtest scenario (vmtest/packages.py, needs() = 'package of commit X did not arrive'); the installer rebuilds the eix index after the package update
- e4196cdf1e Console relay as its own unprivileged process: horcrux-relay takes VNC and serial sessions from root horcrux-api, SPICE link replies are size-capped
- d56faa5f85 Package update: up to three binary passes (a new slot appears only after the first)
- 3c1ec8ad6c Package update: plain emerge-webrsync (gemato verifies; the deprecated webrsync-gpg keyring path failed on Patronus)
- 5d86b48ace Package update: step the live clock first (the tree snapshot is named by date)
- 2f528e9fe1 Package update: tree signature check works on Patronus (PORTAGE_GPG_DIR); signing test knows the fresh-install workflow
- f04c79da6e Package update: a file owned by another package is not deleted by the old owner's unmerge
- 7d69210f90 Package update puts back a file the update took away (os-release owned by horcrux-release)
- a2d00cfd4d Offline install without an offline payload skips the machine-profile packages instead of failing; qemu-test: timezone via localtime, detached fallback emerge
- 9d8221e26e Image builds are collected: one weekly build of the changed set; the installer fetches the newest packages
- 68c058965c binhost: GitHub fallback for every binhost repo, without a hand edit
- 7ee45d66c5 installer: enable horcrux-netguard on installed systems; mgmt-redundancy prints the unit's state when it is not active
- 937c3800ec versioning: one source for version, commit, build time and channel; weekly release job; dailies are pre-releases of the next release
- f1b5e9187a live-installer: mount the ESP with -t vfat (mount(8) found no type twice, so vfat was never loaded); the text walk derives Services TABs per product profile
