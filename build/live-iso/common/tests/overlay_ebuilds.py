"""The one place that lists the REAL ebuilds of an overlay package directory.

The overlay keeps an ALIAS ebuild for every pruned build (ci/overlay-aliases.py: first line `# horcrux-alias`, only the identity, IUSE and
dependencies of the build, no source, no phases, pkg_pretend dies). A test or script that globs `horcrux-bin-*.ebuild` / `horcrux-release-*.ebuild`
to check what an ebuild installs must not see them (iso-guard run 64573: three tests read hundreds of aliases and failed). Use this helper.
Shell scripts: ci/real-ebuilds.sh (same rule).
"""
import os

MARK = "# horcrux-alias"          # ci/overlay-aliases.py MARK


def is_alias(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            return f.read(512).lstrip().startswith(MARK)
    except OSError:
        return False


def real_ebuilds(directory):
    """sorted file names of the ebuilds in `directory` that are not aliases"""
    return sorted(f for f in os.listdir(directory) if f.endswith(".ebuild") and not is_alias(os.path.join(directory, f)))


def alias_ebuilds(directory):
    return sorted(f for f in os.listdir(directory) if f.endswith(".ebuild") and is_alias(os.path.join(directory, f)))
