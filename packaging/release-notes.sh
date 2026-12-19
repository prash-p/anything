#!/bin/sh
# Writes the text for the page of a release to standard output:
#
#   packaging/release-notes.sh <version>
#
# What is new is the part of CHANGELOG.md about that version; the rest is
# packaging/release-notes.md, and a word about the warnings that Windows
# and macOS show when no certificate is configured (see windows/sign.sh;
# for macOS the release workflow says in MACOS_NOTARIZED whether Apple
# has seen the application).
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
version=${1:?the version}

new=$(awk -v version="$version" '
    /^## / { on = ($2 == version); next }
    on' "$root/CHANGELOG.md")
if [ -z "$new" ]; then
    echo "release-notes: CHANGELOG.md says nothing about version $version" >&2
    exit 1
fi

echo "## What is new"
# Not with echo: the echo of some shells (dash, which is sh on the machines
# that make a release) reads a backslash in what it is given as the start
# of something else, and the paths of Windows are full of them. `\a` in
# `scoop\persist\anything` came out as a bell, and `\\?\` as `\?\`.
printf '%s\n' "$new"
echo
cat "$root/packaging/release-notes.md"
if ! "$root/packaging/windows/sign.sh" --configured; then
    cat <<'NOTE'

The Windows programs of this release are not code-signed, so Windows may
show a "Windows protected your PC" notice the first time: choose **More
info**, then **Run anyway**.
NOTE
fi
if [ "${MACOS_NOTARIZED:-}" != true ]; then
    cat <<'NOTE'

The application for macOS is not notarized by Apple, so macOS refuses to
open it the first time. Try to open it once, then allow it in **System
Settings → Privacy & Security** with **Open Anyway**. (Or, in a terminal:
`xattr -dr com.apple.quarantine /Applications/Anything.app`.)
NOTE
fi
