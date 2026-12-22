#!/usr/bin/env python3
"""Write the `[patch]` block at the end of Cargo.toml that swaps official craft-libs for this fork's copy.

Usage: python3 -I fork/craft-libs-patch.py <commit on techneissa/craft-libs>

The dependency lines in Cargo.toml stay exactly as official has them, so an official craft-libs bump merges without a
clash. The block names every craft-libs package in Cargo.lock: a package left out would be built twice, from two
sources, and its types would not match. After an official bump: put the fork's commits on the new craft-libs commit
(fork/craft-libs.md), run this, then `cargo metadata` to refresh Cargo.lock.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OFFICIAL = "https://github.com/storytold/craft-libs"
FORK = "https://github.com/techneissa/craft-libs"
BEGIN = "# BEGIN fork craft-libs (written by fork/craft-libs-patch.py; do not edit by hand)\n"
END = "# END fork craft-libs\n"


def main() -> None:
    if len(sys.argv) != 2 or not re.fullmatch(r"[0-9a-f]{40}", sys.argv[1]):
        sys.exit(__doc__)
    names = set()
    for package in (ROOT / "Cargo.lock").read_text().split("[[package]]")[1:]:
        source = re.search(r'^source = "git\+([^?"#]+)', package, re.M)
        if source and source[1] in (OFFICIAL, FORK):
            names.add(re.search(r'^name = "(.+)"', package, re.M)[1])
    if not names:
        sys.exit("Cargo.lock has no craft-libs package")
    lines = [f'{n} = {{ git = "{FORK}", rev = "{sys.argv[1]}" }}\n' for n in sorted(names)]
    block = BEGIN + f'[patch."{OFFICIAL}"]\n' + "".join(lines) + END
    path = ROOT / "Cargo.toml"
    text = path.read_text()
    text = re.sub(re.escape(BEGIN) + ".*?" + re.escape(END), "", text, flags=re.S).rstrip("\n")
    path.write_text(text + "\n\n" + block)
    print(f"{len(names)} craft-libs packages at {sys.argv[1][:10]}")


main()
