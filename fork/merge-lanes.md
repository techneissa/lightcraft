# The brief for a merge split over lanes

`python3 -I fork/upstream.py lanes N` fills in the part below the line and writes it as `fork/merge-brief.md`; `finish`
removes that file again. Choices that outlive one merge go in [merge-decisions.md](merge-decisions.md), never here.

<!-- template -->
# Merge brief: official {{OFFICIAL}}

Official `{{OFFICIAL}}` goes into the fork at `{{FORK}}`; common ancestor `{{BASE}}`. The branch `{{BRANCH}}` holds the merge
with its clash markers still in the files (`<<<<<<<` ours, `|||||||` the ancestor, `=======`, `>>>>>>>` official). Each lane
settles the files on its list below; no file is on two lists.

## Rules for every lane

1. Read `fork/merge-decisions.md` first: those choices are settled. `grep -l '<path>' fork/*.md` names the fork feature that
   owns a hook in a file, and that note says what must survive.
2. Default: keep both sides. Official's change goes in, and the fork's hook moves to where the official code now is. When
   the official side only moved, renamed or reformatted code, take its shape and put the fork's change in it.
3. See what each side meant before choosing: `git diff {{BASE}} {{FORK}} -- <file>` (ours),
   `git diff {{BASE}} {{OFFICIAL}} -- <file>` (official). Never settle a clash by taking one whole side unless the other
   side's change is already in it, or a settled decision says so.
4. Every fork feature survives (`fork/features.sh` lists them). Official code the fork has deliberately replaced stays out.
5. Files without markers in your crates can still be wrong: official may have renamed something the fork calls, or both sides
   added the same thing. Search your own area for such cases once the markers are gone. In a file on another lane's list,
   change nothing; report it.
6. Tests: keep both sides' tests. An official test that checks behaviour the fork replaced is changed to check the fork's,
   and named in your reply. Never weaken, ignore or delete a fork test.
7. When both sides built the same new feature and `merge-decisions.md` does not settle it: keep the fork's working, put
   official's beside it if both can live together, and report it. Do not stop to ask.
8. The fork's additions stay out of official's files where they have a place of their own (`fork/merging.md`):
   translations, What's New entries, tracker rows, `mod` lines and list entries.

## Decided for this merge

None yet. techneissa's answers for this merge go here before the lanes start.

## Checks

The branch does not build until all lanes are joined, so run no cargo command in this round. Your files are done when
`git grep -nE '^(<<<<<<<|\|\|\|\|\|\|\||=======$|>>>>>>>)' -- <your files>` prints nothing and
`rustfmt --check --edition 2024 --config skip_children=true <file>` can parse each Rust file you touched (fix formatting it
reports in your own hunks). Commit on your own branch, in a few commits by area; push nothing.

## Lists

The number is how many places clash.

{{LISTS}}
