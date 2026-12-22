#!/usr/bin/env python3
"""Copies each feature's text from its own note into the fork's What's New and tracker files, after a merge.

A feature branch never edits fork/whats-new.md or fork/parity-checklist.md (every branch would, and two branches adding
to them clash). It keeps its text in its own fork/<slug>.md instead, under two optional headings:

  ## What's New entry     the `### Title` block for fork/whats-new.md
  ## Parity rows          table rows for fork/parity-checklist.md (`| LR-REM-DETECT | … |`)

Run after merging a branch into custom (once, whoever merges):  python3 -I fork/sync-docs.py
It adds what is missing and leaves what is there alone, so running it twice changes nothing:
- an entry whose `### Title` line is not in fork/whats-new.md goes first under today's `## YYYY-MM-DD` heading;
- a row whose id is not in fork/parity-checklist.md goes to the end of its section, then `cargo xtask parity --write`
  refreshes the summary table there. A row with an id official also has replaces official's row.
Commit the result on custom as "docs: sync fork notes". `--no-summary` skips the cargo step.
"""

import datetime
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WHATS_NEW = ROOT / "fork/whats-new.md"
ROWS = ROOT / "fork/parity-checklist.md"
OFFICIAL_ROWS = ROOT / "docs/parity-checklist.md"
ENTRY_HEADING = "## What's New entry"
ROWS_HEADING = "## Parity rows"
ROW = re.compile(r"\| ((?:LRC?|MENU|KEYC?)-[A-Z0-9]+)(-[A-Z0-9-]+)? \|")
TABLE = "| Id | Feature | Tier | Status | Evidence | Missing / notes |\n|---|---|---|---|---|---|\n"


def section(text, heading):
    """The text under `heading` up to the next `## ` heading."""
    found = re.search(rf"^{re.escape(heading)}\n(.*?)(?=^## |\Z)", text, re.S | re.M)
    return found[1].strip("\n") if found else ""


def add_entries(entries):
    """Insert the entries missing from fork/whats-new.md; returns the titles added."""
    text = WHATS_NEW.read_text(encoding="utf-8")
    present = set(text.splitlines())
    new = [e for e in entries if e.splitlines()[0] not in present]
    if new:
        today = f"## {datetime.date.today()}\n\n"
        if today not in text:
            at = text.index("\n## ") + 1
            text = text[:at] + today + text[at:]
        text = text.replace(today, today + "".join(f"{e}\n\n" for e in new), 1)
        WHATS_NEW.write_text(text, encoding="utf-8")
    return [e.splitlines()[0] for e in new]


def headings(text):
    """The section each kind of id is in: `LR-REM` -> `## I. Remove / healing (REM)`"""
    found, heading = {}, ""
    for line in text.splitlines():
        if line.startswith("## "):
            heading = line
        elif row := ROW.match(line):
            found.setdefault(row[1], heading)
    return found


def add_rows(rows):
    """Insert the rows whose id is missing from fork/parity-checklist.md; returns the ids added."""
    text = ROWS.read_text(encoding="utf-8")
    homes = headings(OFFICIAL_ROWS.read_text(encoding="utf-8")) | headings(text)
    added = []
    for row in rows:
        name = row.split("|")[1].strip()
        if f"\n| {name} |" in text:
            continue
        kind = ROW.match(row)
        if not kind or kind[1] not in homes:
            sys.exit(f"parity row `{name}`: no section has rows like it")
        heading = homes[kind[1]]
        if f"\n{heading}\n" not in text:
            text = text.replace("\n## Revision history\n", f"\n{heading}\n\n{TABLE}\n## Revision history\n", 1)
        body = section(text, heading)
        text = text.replace(f"{heading}\n\n{body}\n", f"{heading}\n\n{body}\n{row}\n", 1)
        added.append(name)
    if added:
        ROWS.write_text(text, encoding="utf-8")
    return added


def main():
    entries, rows = [], []
    for file in sorted((ROOT / "fork").glob("*.md")):
        text = file.read_text(encoding="utf-8")
        if entry := section(text, ENTRY_HEADING):
            if not entry.startswith("### "):
                sys.exit(f"{file.name}: `{ENTRY_HEADING}` must start with a `### Title` line")
            entries.append(entry)
        rows += [line for line in section(text, ROWS_HEADING).splitlines() if ROW.match(line)]
    titles, ids = add_entries(entries), add_rows(rows)
    for title in titles:
        print("whats-new: added", title)
    for name in ids:
        print("parity: added", name)
    if not titles and not ids:
        print("docs already in sync")
    elif ids and "--no-summary" not in sys.argv:
        subprocess.run(["cargo", "xtask", "parity", "--write"], cwd=ROOT, check=True)


if __name__ == "__main__":
    main()
