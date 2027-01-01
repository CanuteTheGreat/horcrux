# Which build is this? One number everywhere

Every Horcrux build says what it is in the same words everywhere: version, channel (`release` or `daily`), commit, build time.
Policy for what a version number means and how updates and rollback work: [UPDATE-POLICY.md](UPDATE-POLICY.md).

## The number

| Place | Release `0.2.0` | Daily after it |
|---|---|---|
| `Cargo.toml` (workspace) | `0.2.0` | `0.2.1-dev` |
| Portage `horcrux-bin` / `horcrux-release` | `0.2.0` | `0.2.1_pre<YYYYMMDDHHMM>` (UTC time of the build) |
| `horcrux --version`, API, web UI | `0.2.0 release <commit>` | `0.2.1-dev daily <commit>` |

`main` always carries the NEXT patch number as `X.Y.Z-dev`. A daily build of it is the Portage version `X.Y.Z_pre<stamp>`: above the last
release and below the release it leads up to (Portage puts `_pre` under the plain version, `_p` above it). So every move is an upgrade:
legacy `0.1.0_p<stamp>` -> `0.2.0_pre<stamp>` -> `0.2.0` -> `0.2.1_pre<stamp>` -> `0.2.1` -> ... and a daily machine reaches the next release
without a downgrade. A minor release (`0.3.0`) is also above every `0.2.x_pre`. The live ebuild `9999` stays above everything and is never
chosen unless asked for (no keywords).

Order table (lowest first; proved with `ci/relkit.py check-order`, the unit test `test_versioning.py`, and real Portage, see below):

| Portage version | What it is |
|---|---|
| (template) | `files/horcrux-bin.ebuild.template`: no version, no release, not an ebuild of the overlay (until 2026-12-31 it was `0.1.0` and counted as the first Stable release, see UPDATE-POLICY.md); image builds from a local tarball use the newest cut ebuild |
| `0.1.0_p<stamp>` | the OLD scheme daily, installed on every machine today |
| `0.2.0_pre<stamp>` | dailies before the first release (Cargo `0.2.0-dev`) |
| `0.2.0` | first release |
| `0.2.1_pre<stamp>` | dailies after it (Cargo `0.2.1-dev`) |
| `0.2.1` | patch release |
| `0.2.2_pre<stamp>` ... `0.3.0` | dailies, then a minor release cut from that line |
| `1.0.0` | ... |
| `9999` | live ebuild |

## The version in the rules of each target (ci/relkit.py format)

Every target has its own grammar, and "0.2.0-dev" is valid in almost none of them. `ci/relkit.py format FMT [VERSION] [STAMP]` is the ONE place
that translates the Cargo version (`X.Y.Z` or `X.Y.Z-dev`); every script calls it, and `ci/check-version-sources.py` (run by
`ci/test_relkit_formats.py`) fails when a script reads or cuts the workspace version itself. In every format a dev build is newer than the last
release and older than the release it leads up to; the real tool of each target proves it (`ci/proof-version-formats.sh`).

| Target | Rule | `0.2.0` | `0.2.0-dev` | Judged by |
|---|---|---|---|---|
| Portage ebuild (horcrux-bin) | `_pre<stamp>` is below the release | `0.2.0` | `0.2.0_pre<stamp>` (`format portage` = `0.2.0_pre`) | Portage `vercmp` |
| Portage image/asset cuts (guest tools image) | `_p` above, `_pre` below | `0.2.0_p<stamp>` | `0.2.0_pre<stamp>` (`format image-pv`) | Portage, `gentoo/ci/check-ebuild-names.py` |
| deb, rpm | `~` sorts before the end | `0.2.0` | `0.2.0~dev` | `dpkg --compare-versions`, `rpm -U` |
| apk | `_pre` suffix; `-` ends the version | `0.2.0` | `0.2.0_pre` | `apk version -t` |
| pacman | no `-` or `:`; letters glued to the number are older (`0.2.0.dev` and `0.2.0~dev` are NEWER) | `0.2.0` | `0.2.0dev` | `vercmp` |
| MSI ProductVersion | three numbers (<256.<256.<65536), only these are compared | `0.2.50` | `0.2.0` (patch = 100 x Z, +50 for a release) | `msiinfo`, the Upgrade table |
| INF DriverVer | four numbers < 65536 | `0.2.0.1` | `0.2.0.0` | INF line, DLL text |
| Apple (plist, MARKETING_VERSION) | up to three integers | `0.2.0` | `0.2.0` (the build number orders them) | plist, `ci/ios/check-ios.py` |
| Android | versionName any text, versionCode integer that grows | `0.2.0` / 20050 | `0.2.0-dev` / 20000 | Gradle reads `relkit.py` |
| ISO volume id | `A-Z 0-9 _`, 32 characters | `HORCRUX_0_2_0` | `HORCRUX_0_2_0_DEV` | |
| Cargo, Docker tag (the commit is the tag), SBOM purl, Terraform | semver as it is | `0.2.0` | `0.2.0-dev` | CycloneDX schema, purl parser |

The update checks (policy tool, API, CLI, web UI) compare Portage versions of installed packages and agree with Portage. The Cargo string itself,
if one is ever handed to them, is the dev line `0.2.0_pre`: newer than any `0.1.x`, older than every `0.2.0_pre<stamp>` and than `0.2.0`.

## Where the build identity comes from

ONE source: the `horcrux_common::buildinfo` module (`horcrux-common/build.rs`). `build.rs` reads three environment variables and nothing else (it
never runs git and never reads the clock, so the same source and variables give the same binary):

| Variable | Value |
|---|---|
| `HORCRUX_BUILD_COMMIT` | full commit hash |
| `HORCRUX_BUILD_EPOCH` | commit time, seconds since 1970 UTC (not the time of the build) |
| `HORCRUX_BUILD_CHANNEL` | `release` or `daily` |

Missing or malformed values become the text `unknown`. Who sets them:

- the image build (`build/live-iso/build.sh` -> `Dockerfile.app`): commit and commit time of the checkout; `release` for a `v*` tag build, else `daily`.
  The same values go into `usr/share/horcrux/build-info` of the manager tarball;
- the source ebuilds (`app-emulation/horcrux-9999`: daily; `horcrux-X.Y.Z`: release): `EGIT_VERSION` and its commit time;
- `app-emulation/horcrux-bin` writes the release file from the tarball's `build-info` and its own version (`_pre` = daily).

## Where it is shown

| Place | How |
|---|---|
| CLI | `horcrux --version` (one line), `horcrux version` (report; `-o json`), `horcrux host versions` (also the manager's build) |
| API | `GET /api/system/version` (running build + the installed package record), `GET /api/system/versions` (`build` field), `GET /api/health/detailed` (`version` = compact `0.2.1-dev+<commit>.daily`, plus `build`) |
| Web UI (classic and new look) | System > About: a build table for the manager and for the web UI bundle, build time in the browser's time zone with UTC beside it |
| Support bundle | `version.txt` and `build` in `summary.json` ([SUPPORT-BUNDLE.md](SUPPORT-BUNDLE.md)) |
| Release file | `/etc/horcrux-release` (symlink to `/usr/lib/horcrux-release`, written by the package), os-release style: `HORCRUX_VERSION`, `HORCRUX_CHANNEL`, `HORCRUX_COMMIT`, `HORCRUX_BUILD_EPOCH`, `HORCRUX_BUILD_TIME` (Pacific), `HORCRUX_PACKAGE` |
| `/etc/os-release` | `VERSION_ID`, `BUILD_ID`, `HORCRUX_CHANNEL` (sys-apps/horcrux-release) |
| Rustinion | reads `version` of `/api/health/detailed` (now `0.2.1-dev+<commit>.daily`) and the release file |

Times are UTC epoch in data; our own text (CLI, release file) shows Pacific time (`2026-12-23 05:10 PST`) next to UTC; the web UI formats the epoch in the browser.

## Which systems follow what

Not decided here. Tracks (stable, testing, daily) and what an installed system follows are designed in
horcrux-update-policy-20261223 (design: update-policy-20261223/SPEC.md). This page only fixes the version names and their order.

## Weekly release

`ci/release-weekly.py` (workflow `release-weekly.yml`, Tuesday 08:17 Pacific; fires at 15:17 and 16:17 UTC and the Pacific hour decides):

1. skips unless Tuesday 08:xx Pacific, main is green (`ci.yml`, nightly ISO gate), and something user-visible changed since the last tag;
2. until the first release of this scheme: waits for the web UI v2 lanes B-F (`ci/release-gates.json`) and names the missing ones;
3. patch release by default (the version in Cargo.toml without `-dev`), minor when a commit carries `Release: minor` / `[minor]` / a `!:` subject
   or `docs/release-notes/next.md` has a line `level: minor`;
4. runs `ci/release.sh`, then commits `main` to the next `X.Y.(Z+1)-dev`, pushes main and the tag. The tag push runs `release.yml` and the ISO workflows,
   which publish the manager tarball `horcrux-manager-vX.Y.Z-<arch>.tar.zst`; `bump-horcrux-bin.yml` then cuts `horcrux-bin-X.Y.Z`;
5. prints the short plain list of changes (also the release notes: the CHANGELOG section).

`ci/release-weekly.py plan` shows the decision without changing anything. Agents run it; nobody is asked. The script and `ci/relkit.py` are product
neutral (gates file, repo slug, changelog and release scripts are the only Horcrux parts).
