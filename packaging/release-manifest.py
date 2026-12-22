#!/usr/bin/env python3
"""Writes latest.json, the description of a release that Anything reads when
it looks for a new version.

    packaging/release-manifest.py <folder with the downloads> <version> <base address>

The downloads are expected under the names that the packaging scripts give
them; each one found is listed with its size and SHA-256. <base address> is
where the files of the release will be fetched from, without the file name.
The description is written to <folder>/latest.json and must be signed with
packaging/sign-update.sh before it is published: a program that was built
with the key in packaging/update-key.pub believes no other.
"""

import hashlib
import json
import os
import re
import sys

# name of the download, the system it is for, what kind of download it is
DOWNLOADS = [
    ("anything-{version}-windows-x64-setup.exe", "windows-x86_64", "installer"),
    ("anything-{version}-linux-x86_64.tar.gz", "linux-x86_64", "archive"),
    ("anything-{version}-x86_64.AppImage", "linux-x86_64", "appimage"),
    ("anything-{version}-anylinux-x86_64.AppImage", "linux-x86_64", "anylinux-appimage"),
    # One download for both kinds of Mac.
    ("anything-{version}-macos-universal.tar.gz", "macos-aarch64", "archive"),
    ("anything-{version}-macos-universal.tar.gz", "macos-x86_64", "archive"),
]


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as file:
        for block in iter(lambda: file.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def main(argv):
    if len(argv) != 4:
        sys.exit(__doc__)
    folder, version, base = argv[1], argv[2], argv[3].rstrip("/")
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        sys.exit(f"release-manifest: {version} is not a version like 1.2.3")
    if not base.startswith("https://"):
        sys.exit("release-manifest: the base address has to be an https address")
    packages = []
    for pattern, platform, kind in DOWNLOADS:
        name = pattern.format(version=version)
        path = os.path.join(folder, name)
        if not os.path.isfile(path):
            print(f"release-manifest: no {name}; left out", file=sys.stderr)
            continue
        packages.append(
            {
                "platform": platform,
                "kind": kind,
                "url": f"{base}/{name}",
                "size": os.path.getsize(path),
                "sha256": sha256(path),
            }
        )
    if not packages:
        sys.exit(f"release-manifest: no downloads of version {version} in {folder}")
    manifest = {
        "product": "anything",
        "version": version,
        "notes": os.environ.get("RELEASE_NOTES_URL") or f"{base}/",
        "packages": packages,
    }
    out = os.path.join(folder, "latest.json")
    with open(out, "w", encoding="utf-8", newline="\n") as file:
        json.dump(manifest, file, indent=2)
        file.write("\n")
    print(out)


if __name__ == "__main__":
    main(sys.argv)
