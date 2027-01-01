#!/usr/bin/env python3
"""Adds the checksums that committed versions of contentdb.yaml have had to checksums.txt.

Lines are only ever added: those already there stay as they are, with what was written after the date.
Needs the whole git history, not a shallow clone."""
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FILE = ROOT / "checksums.txt"
HEADER = """\
# The checksum of every package and runtime the recipes have had, so that older ones can still be verified.
# packaging/update-checksums.py adds new ones from the git history; lines are never removed or reordered.
#
# checksum, recipe, date, and for some a mark:
#   released             a released runtime that differs from what its recipe builds, and isn't outdated
#   withdrawn <reason>   a package with a known problem
"""


def git(*args):
    return subprocess.run(["git", "-C", ROOT, *args], check=True, stdout=subprocess.PIPE, encoding="utf-8").stdout


def recipes(text):
    """The keys of each recipe that are text on one line (reading all versions with a YAML parser takes minutes)"""
    first = re.search(r"^( *)- ", text, re.M)
    if not first:
        return []
    indent = first[1]
    key = re.compile(rf"^{indent}[- ] ([a-z0-9_]+): *(.*?) *$", re.M)
    out = []
    for entry in re.split(rf"^(?={indent}- )", text, flags=re.M)[1:]:
        # a value is quoted, or ends at a comment
        out.append({k: v[1:].split(v[0])[0] if v[:1] in ("'", '"') else re.split(r"\s+#", v)[0] for k, v in key.findall(entry)})
    return out


def full_id(recipe, by_id):
    def get(key):
        r, seen = recipe, 0
        while r and key not in r and seen < 10:
            r, seen = by_id.get(r.get("base")), seen + 1
        return (r or {}).get(key)
    return recipe["id"] if get("kind") == "runtime" else f"{recipe['id']}:{get('provider')}:{get('platform')}"


def main():
    if git("rev-parse", "--is-shallow-repository").strip() == "true":
        sys.exit("This is a shallow clone: get the whole history with `git fetch --unshallow`")
    text = FILE.read_text() if FILE.exists() else HEADER
    known = {tuple(line.split()[:2]) for line in text.splitlines() if line.strip() and not line.startswith("#")}
    new = []
    for commit in git("log", "--reverse", "--format=%H %cs", "--", "contentdb.yaml").splitlines():
        commit, date = commit.split()
        entries = recipes(git("show", f"{commit}:contentdb.yaml"))
        by_id = {r["id"]: r for r in entries if "id" in r}
        for r in entries:
            checksum = r.get("xxh3sum", "")
            if "id" not in r or not re.fullmatch("[0-9a-f]{16}", checksum):
                continue
            line = (checksum, full_id(r, by_id))
            if line not in known:
                known.add(line)
                new.append(f"{line[0]}  {line[1]}  {date}\n")
    if new or not FILE.exists():
        FILE.write_text(text + "".join(new))
    print(f"{len(new)} new checksums")


if __name__ == "__main__":
    main()
