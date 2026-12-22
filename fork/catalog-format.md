# The fork's own catalog format name

List: the fork writes its library as `"format":"lightcraft-catalog-fork"` with its own version counter, so an official build refuses a fork library untouched and one number never means two formats; every upgrade keeps the files it replaces, as official builds do. Branch `batch/2026-11-08`.

## What it does

Official builds and the fork used to share `"format":"lightcraft-catalog"` and one counter, and the same number came to mean two formats (the fork's 12 was local camera profiles; the official 12 is shared segmentation grids). From 2026-11-09 the fork writes `lightcraft-catalog-fork`, version 1 (official 12 plus the fork's camera profiles and edited camera values). An official build refuses it before reading anything else (it reads only `format` and `version` first); so do fork builds from before the change ("not a LightCraft catalog"), leaving it untouched.

This build reads:

| Format | Version | Read as |
|---|---|---|
| `lightcraft-catalog-fork` | 1 to `fork_format::VERSION` | the fork format of that number |
| `lightcraft-catalog-fork` | higher | refused, untouched (newer) |
| `lightcraft-catalog` | 0 to 11 | shared history, upgraded |
| `lightcraft-catalog` | 12 | official (shared grids) or fork (camera profiles): read whole, upgraded |
| `lightcraft-catalog` | 13 | official (Lens Blur) or fork (camera profiles): read whole, upgraded |
| `lightcraft-catalog` | 14 | official (bursts arranged by hand) or fork builds before the rename (edited camera values): read whole, upgraded |
| `lightcraft-catalog` | 15 to 27 (`fork_format::OFFICIAL_VERSION`) | official alone (per-photo denoiser, lens lookups, lens profiles chosen by hand; from 18 source facts of a relink, measured lens shading, missing-metadata smart albums, History's Import step, film fields, Custom Order, DNG origins): read whole, upgraded |
| `lightcraft-catalog` | 28 and up | refused, untouched (newer) |

12, 13 and 14 need no guess: a snapshot is read field by field by name, and the two meanings of 12 (and of 13, and of 14) use different fields, so a file of either (or one holding both) reads exactly. The official 13 (Lens Blur, official update of 2026-11-12) is `lens_blur` in develop settings and mask adjustments; the official 14 (official update of 2026-12-01) is `Analysis.rank`, bursts arranged by hand. 15, 16 and 17 (official update of 2026-12-12) and 18 to 27 (official update of 2026-12-22) are the official format alone: no fork build wrote them. No official build has written 28.

Every upgrade first keeps the files the library was, snapshot and log, the way official builds do (`docs/catalog-persistence.md`): one set per upgrade, `catalog.snap.v<N>-<seq>` and `catalog.log.v<N>-<seq>`, named `fork<N>` instead of `v<N>` for one of the fork's own formats. The fork differs in one thing: a library whose upgrade can't be written (or whose set can't be kept) opens, but nothing is appended to its log until a snapshot upgrades it (`Journal::upgrade_pending`), and `LoadReport::upgraded_from` names the format it was in also then.

Fork builds up to 2026-12-01 kept their own `catalog.snap.before-upgrade` (the first older snapshot only, without the log) beside the official set, so one upgrade made two backups. That copy is gone from the code; a file an earlier build left is never read, replaced or removed. As in official builds, the browser build keeps no copies.

**A new fork format** (an `Op` variant or serialized field): raise `fork_format::VERSION` and add a row to the format table in `journal.rs`. PR #101 (journal deltas) takes fork version 2; Match Look's residual Look (#90, develop settings `look`) takes 3; a mask's Decontaminate amount (#115, `Mask.decontaminate`) takes 4; Select People's saved selection (#123, `MaskShape::People` `face`, `seg`, `detail`, `edge`) takes 5; Face Reshape (`fork/retouch-reshape.md`, the `fork_retouch` block's `reshape`) takes 6; Portrait Background (#141, `fork_retouch.global.background` `blur`, `swap`, `clean`, `with`) takes 7; the Portrait tab's Refine strokes (#99, `fork_retouch.refine`, `fork_retouch.faces[].refine`) take 8. Assisted Culling's eyes (`fork/ai-culling.md`, `Analysis.eyes`) take 9. The official 13's Lens Blur fields (official update of 2026-11-12) take 10. Relight's `fork_relight` block (#288) takes 11; its list of lights (#299: the block is `{lights, darken}`; fork 11's one-light block reads as one light) takes 12; each light's gel, pattern and haze (#302: seven optional keys per light, left out at their default) take 13; each light's type and its numbers (#300: `kind` and eleven optional keys per light, left out at their default) take 14; a Rim's side (#319: `rimAngle` and `rimSide`, left out at their default) takes 15; each light's shadows (#315: one optional key, `shadows`, left out at its default) take 16; a pattern's openness (#316: one optional key, `patternOpen`, left out at its default) takes 17; each light's Forward Scatter and Dust (#317: `scatter` and `dust`, left out at their defaults) take 18; each light's Low Mist, Mist Height and Distance Fade (#331: `mist`, `mistHeight` and `fade`, left out at their defaults) take 19; a softbox's aim (#335: `boxAimH` and `boxAimV`, left out at their default 0) takes 20; a spot's sharp cone and each light's visible source (#334: `spotSharp` and `source`, left out at their default, and a Cone Angle down to 2) take 21; Relight's underwater look (#333: the `water` object of `fork_relight`, left out at its defaults) takes 22; each light's Edge Glow and Sunburst (#332: `edgeGlow` and `sunburst`, left out at their default) take 23; a sun's Sky Rays, their shape and centre, and Opposite Rays (#330: `skyRays`, `rayCount`, `rayLength`, `rayWidth`, `rayVariation`, `rayDirection`, `raySpread`, `raySoftness`, `rayBlocking`, `oppositeRays`, `raysPlaced`, `raysX`, `raysY`, left out at their defaults) take 24; several Reflections boxes (#363: `reflection.area` written as a list from two boxes on) take 25; Recolor's list of colour swaps (#460: `fork_color_swaps`, left out while empty) takes 26. The official 14's bursts arranged by hand (`Analysis.rank`, official update of 2026-12-01) take 27. Opening a fork library older than 27 also renumbers the fork's own processes, which the official update overtook: 9 (brush Flow per radius) becomes 15 and 10 (a stroke's one soft edge) becomes 16, in the develop settings, versions, history and import look (`fork_format::renumber_processes`); an official library's 10 stays the official checked white balance. Keep Color's `fork_keep_color` block (#492, left out while at default) takes 28. Its area's `invert` (also Recolor's, `fork_color_swaps[].area`; left out while false, so an older edit reads the same) is part of 28, not a new version. The official 15, 16 and 17 and the RGB channel mixer (official update of 2026-12-12) take 29; on that upgrade the AI Denoise settings of an older library are pinned to the model it used (`pin_legacy_denoise`), so pictures denoised before keep their model. The official 18 to 27 (official update of 2026-12-22: the file facts of a relink, measured lens shading, the measurement border and film toning of Convert Negative, missing-metadata smart albums, History's Import step, the sidecar's profile, film stock, camera and lens, Custom Order, DNG origins) take 30. The official journal's checks of what a reader of a library still in an older format can't replay (`needs_snapshot_for`, and the log tags older builds refuse) compare its official level (`fork_format::official_level`: fork 1 to 9 count as official 12, 10 to 26 as 13, 27 and 28 as 14, 29 as 17), and come after the fork's own rule that nothing is appended while an upgrade is pending. `renumber_processes` still touches only fork libraries before 27: a fork library's 18 and the official 19 to 28 are read as they are.

**An official format past 17** (an official update changes `VERSION` in `journal.rs`, which clashes with the fork's line there): raise `fork_format::OFFICIAL_VERSION` and the fork's `VERSION`, and read the new official fields. Refuse what is unclear rather than guess. The official 13 (2026-11-12) went this way: fork 10; the official 14 (2026-12-01): fork 27; the official 15 to 17 (2026-12-12): fork 29; the official 18 to 27 (2026-12-22): fork 30. Add the new fork number to `fork_format::official_level`.

## Branch

`batch/2026-11-08`

## Own files

`crates/catalog/src/fork_format.rs`, `crates/catalog/src/tests_fork_format.rs`

## Hooks in official files

catalog `lib.rs` (`pub mod fork_format`), `journal.rs` (`VERSION` re-exported from `fork_format`, the header check in `Journal::open`, `format_label`, `Journal::upgrade_pending`, the format name in both snapshot writers, the format table), tests `tests_format_version.rs`, `tests_grids.rs`, `tests_journal.rs` (current-format fixtures use the fork name)

## Tests

`fork_format`, `tests_format_version`, `tests_grids`, `tests_journal`
