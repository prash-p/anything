#!/usr/bin/env python3
"""Tallies the downloads of Anything's releases, per release and per system.

    scripts/download_stats.py [--repo OWNER/NAME] [--csv]

Reads the download counts that GitHub keeps for every file of every release
(through the `gh` command, which must be signed in) and adds up the ones that
are programs for people: installers, archives, AppImages, packages. The files
that only describe a release (latest.json, its signature, SHA256SUMS.txt) are
left out of the tallies; the count of latest.json is shown on its own, because
every copy of Anything that looks for a new version fetches it, which makes it
the nearest thing there is to a count of the copies in use.

Downloads are not people: a re-download, a build server or a mirror counts
too, and nobody who built the program from source or switched the update
check off is in the numbers at all.
"""

import argparse
import csv
import json
import re
import subprocess
import sys

# first match wins; the order matters (the .deb before "linux" in a name)
SYSTEMS = [
    ("windows", re.compile(r"windows", re.I)),
    ("macos", re.compile(r"macos", re.I)),
    ("linux", re.compile(r"linux|\.AppImage$|\.deb$|\.rpm$", re.I)),
]
# files that describe a release rather than being the program
SIDE_FILES = re.compile(r"^(latest\.json(\.minisig)?|SHA256SUMS\.txt)$")


def system_of(name):
    for system, pattern in SYSTEMS:
        if pattern.search(name):
            return system
    return "other"


def releases(repo):
    out = subprocess.run(
        ["gh", "api", "--paginate", f"repos/{repo}/releases?per_page=100"],
        capture_output=True, text=True,
    )
    if out.returncode != 0:
        sys.exit(f"gh api failed: {out.stderr.strip() or out.stdout.strip()}")
    # --paginate prints one JSON array per page, back to back
    text, pages, decoder, i = out.stdout, [], json.JSONDecoder(), 0
    while i < len(text):
        while i < len(text) and text[i].isspace():
            i += 1
        if i >= len(text):
            break
        page, i = decoder.raw_decode(text, i)
        pages.extend(page)
    return pages


def tally(rels):
    """One row per release, oldest first: tag, count per system, update checks."""
    rows = []
    for rel in sorted(rels, key=lambda r: r["created_at"]):
        row = {"tag": rel["tag_name"], "windows": 0, "macos": 0, "linux": 0,
               "other": 0, "update_checks": 0}
        for asset in rel["assets"]:
            name, count = asset["name"], asset["download_count"]
            if name == "latest.json":
                row["update_checks"] += count
            elif not SIDE_FILES.match(name):
                row[system_of(name)] += count
        row["total"] = sum(row[s] for s in ("windows", "macos", "linux", "other"))
        rows.append(row)
    return rows


COLUMNS = ["tag", "windows", "macos", "linux", "other", "total", "update_checks"]


def print_table(rows):
    totals = {c: sum(r[c] for r in rows) for c in COLUMNS[1:]}
    # leave out the "other" column when nothing fell into it
    cols = [c for c in COLUMNS if c != "other" or totals["other"]]
    totals["tag"] = "all"
    table = [[str(r[c]) for c in cols] for r in rows + [totals]]
    widths = [max(len(c), *(len(line[i]) for line in table)) for i, c in enumerate(cols)]

    def line(cells):
        return "  ".join(
            cell.ljust(w) if i == 0 else cell.rjust(w)
            for i, (cell, w) in enumerate(zip(cells, widths))
        )

    print(line(cols))
    print(line(["-" * w for w in widths]))
    for cells in table[:-1]:
        print(line(cells))
    print(line(["-" * w for w in widths]))
    print(line(table[-1]))


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--repo", default="prash-p/anything", help="OWNER/NAME")
    ap.add_argument("--csv", action="store_true", help="print CSV instead of a table")
    args = ap.parse_args()

    rows = tally(releases(args.repo))
    if args.csv:
        w = csv.DictWriter(sys.stdout, fieldnames=COLUMNS, lineterminator="\n")
        w.writeheader()
        w.writerows(rows)
    else:
        print_table(rows)
        print("\nDownloads are not people; update_checks counts latest.json fetches.")


if __name__ == "__main__":
    main()
