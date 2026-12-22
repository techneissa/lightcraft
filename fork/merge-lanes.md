# A big upstream merge, split over lanes

Shared brief for the merge of official `6fec379e3` (22 Dec 2026) into `custom` (`f2e6fb8ab`), common ancestor `97b6d4d6c`.
The starting commit of the branch `merge/upstream-2026-12-22` holds the merge with its conflict markers still in the files
(`<<<<<<< HEAD` ours, `|||||||` the ancestor, `=======`, `>>>>>>> 6fec379e3` official). Each lane settles the files on its
list below; no file is on two lists.

## Rules for every lane

1. Read `fork/merge-decisions.md` first: those choices are settled. `grep -l '<path>' fork/*.md` names the fork feature that
   owns a hook in a file, and that note says what must survive.
2. Default: keep both sides. Official's change goes in, and the fork's hook moves to where the official code now is. When
   the official side only moved, renamed or reformatted code, take its shape and put the fork's change in it.
3. See what each side meant before choosing: `git diff 97b6d4d6c f2e6fb8ab -- <file>` (ours),
   `git diff 97b6d4d6c 6fec379e3 -- <file>` (official). Never settle a conflict by taking one whole side unless the other
   side's change is already in it, or a settled decision says so.
4. Every fork feature survives (`fork/features.sh` lists them). Official code the fork has deliberately replaced stays out.
5. Files without markers in your crates can still be wrong: official may have renamed something the fork calls, or both sides
   added the same thing. Search your own area for such cases once the markers are gone. In a file on another lane's list,
   change nothing; report it.
6. Tests: keep both sides' tests. An official test that checks behaviour the fork replaced is changed to check the fork's,
   and named in your reply. Never weaken, ignore or delete a fork test.
7. When both sides built the same new feature and `merge-decisions.md` does not settle it: keep the fork's working, put
   official's beside it if both can live together, and report it. Do not stop to ask.

## Decided for this merge (techneissa, 2026-12-22)

- **Photos already edited look exactly as they do today.** Official widened its process 18 after the fork took it: its colour
  mixer, colour grading, Highlights and default base curve stages (`mixer_stage`, `grading_stage`, `hs_range`,
  `default_tone`) also run at 18. In the fork a photo saved at 18 must render as `f2e6fb8ab` renders it.
- **Color Mixer, Color Grading and Highlights stay the fork's on every process, 28 included.** Keep official's three stages in
  the tree, switched off in one named place each side (CPU and GPU) reads, so that taking one later is a one-line change.
- The default base curve for camera profiles that have none: taken from process 19 on.
- Processes 19, 22, 23, 24, 26 and 28 are taken with official's numbers; `LATEST` is 28. The fork's own slider maths (Light
  sliders, Sharpening, Vignette, Noise Reduction Contrast) applies under them as it does under 18.
- Catalog: official's formats 18 to 27 are read and become the fork's next format, 30 (`fork/catalog-format.md`,
  "An official format past 17"). An older fork library must open with nothing lost.
- Masking panel, brush preview, AI mask models and hair edges: the fork's. Official's fixes inside them are taken.
- Progress: official's new export queue is taken and shows in the fork's top-bar ring.
- Taken as they are: official's text sizes, rating and flag messages, Auto Fix, Convert Negative, film fields, Custom Order,
  own crop ratios, preset groups, History's Import step, text fields that save when left, the taller filmstrip.
- The download of a file into the Trash exists on both sides (the fork's `trash` crate, official's `photo.trashFiles`):
  keep the fork's commands and dialogs working and report the overlap.

## Checks

The branch does not build until all lanes are joined, so run no cargo command in this round. Your files are done when
`git grep -nE '^(<<<<<<<|\|\|\|\|\|\|\||=======$|>>>>>>>)' -- <your files>` prints nothing and
`rustfmt --check --edition 2024 --config skip_children=true <file>` can parse each Rust file you touched (fix formatting it
reports in your own hunks). Commit on your own branch, in a few commits by area; push nothing.

## Lists

The number is how many places clash.

### Lane A — Rendering: develop, pipeline, gpu, raw, raster, lensdb, denoise-core

- `crates/denoise-core/src/known.rs` (3)
- `crates/develop/src/controls.rs` (2)
- `crates/develop/src/lib.rs` (3)
- `crates/develop/src/presets.rs` (10)
- `crates/develop/src/segmask.rs` (2)
- `crates/gpu/src/ctx.rs` (4)
- `crates/gpu/src/lib.rs` (4)
- `crates/gpu/src/params.rs` (1)
- `crates/gpu/src/render.rs` (37)
- `crates/gpu/src/wgsl/finish.wgsl` (8)
- `crates/gpu/src/wgsl/geom.wgsl` (1)
- `crates/gpu/src/wgsl/map.wgsl` (2)
- `crates/gpu/src/wgsl/mask.wgsl` (1)
- `crates/gpu/tests/fallback.rs` (2)
- `crates/gpu/tests/it/equivalence.rs` (1)
- `crates/gpu/tests/it/main.rs` (1)
- `crates/lensdb/src/lib.rs` (2)
- `crates/pipeline/src/colorops.rs` (1)
- `crates/pipeline/src/curve_input_tests.rs` (1)
- `crates/pipeline/src/finish.rs` (19)
- `crates/pipeline/src/lens_blur.rs` (2)
- `crates/pipeline/src/lib.rs` (24)
- `crates/pipeline/src/local.rs` (7)
- `crates/pipeline/src/lut.rs` (1)
- `crates/pipeline/src/mask_space.rs` (1)
- `crates/pipeline/src/masks.rs` (17)
- `crates/pipeline/src/masks/tests.rs` (3)
- `crates/pipeline/src/spots.rs` (9)
- `crates/pipeline/src/tests.rs` (1)
- `crates/pipeline/src/tests_nr_scale.rs` (1)
- `crates/raster/src/resample.rs` (1)
- `crates/raw/src/hotpixel.rs` (6)

### Lane B — Library: catalog, meta, fetch, sysmem, preview, the engine outside commands, and the UI's render and thumbnail plumbing

- `crates/catalog/src/index.rs` (1)
- `crates/catalog/src/journal.rs` (15)
- `crates/catalog/src/lib.rs` (3)
- `crates/catalog/src/model.rs` (1)
- `crates/catalog/src/query.rs` (1)
- `crates/catalog/src/tests_format_version.rs` (1)
- `crates/engine/src/activity.rs` (7)
- `crates/engine/src/files/load.rs` (2)
- `crates/engine/src/files/probe.rs` (1)
- `crates/engine/src/import/commit.rs` (1)
- `crates/engine/src/import/defaults.rs` (1)
- `crates/engine/src/lib.rs` (29)
- `crates/engine/src/library.rs` (7)
- `crates/engine/src/media.rs` (2)
- `crates/engine/src/media/cache.rs` (1)
- `crates/engine/src/media/render.rs` (3)
- `crates/engine/src/media/session.rs` (17)
- `crates/engine/src/media/source.rs` (1)
- `crates/engine/src/memory.rs` (2)
- `crates/engine/src/prep.rs` (11)
- `crates/engine/src/rename.rs` (2)
- `crates/engine/src/rename/moves.rs` (2)
- `crates/engine/src/rename/plan.rs` (4)
- `crates/engine/src/sidecar.rs` (9)
- `crates/engine/src/smart.rs` (7)
- `crates/engine/src/tests.rs` (4)
- `crates/engine/src/tests/persist.rs` (1)
- `crates/meta/src/xmp.rs` (1)
- `crates/preview/src/disk.rs` (2)
- `crates/preview/src/lib.rs` (1)
- `crates/preview/src/pool.rs` (1)
- `crates/sysmem/src/lib.rs` (1)
- `crates/ui-egui/src/caches.rs` (1)
- `crates/ui-egui/src/region.rs` (1)
- `crates/ui-egui/src/region/tests.rs` (1)
- `crates/ui-egui/src/render.rs` (13)
- `crates/ui-egui/src/render/thumbnail_tests.rs` (1)
- `crates/ui-egui/src/thumb.rs` (2)

### Lane C — Engine commands, AI masks, camera look, export, denoise

- `crates/engine/src/camera_preview.rs` (1)
- `crates/engine/src/camera_preview/look_fit.rs` (3)
- `crates/engine/src/camera_preview/pairs.rs` (10)
- `crates/engine/src/camera_preview/proxy.rs` (1)
- `crates/engine/src/camera_preview/tests.rs` (5)
- `crates/engine/src/cmd.rs` (3)
- `crates/engine/src/cmd/browse.rs` (3)
- `crates/engine/src/cmd/convert.rs` (6)
- `crates/engine/src/cmd/denoise.rs` (5)
- `crates/engine/src/cmd/develop.rs` (8)
- `crates/engine/src/cmd/lens_refresh.rs` (6)
- `crates/engine/src/cmd/library/specs.rs` (14)
- `crates/engine/src/cmd/manage.rs` (1)
- `crates/engine/src/cmd/masks.rs` (14)
- `crates/engine/src/cmd/prefs.rs` (2)
- `crates/engine/src/cmd/previews.rs` (30)
- `crates/engine/src/cmd/query.rs` (1)
- `crates/engine/src/crs.rs` (1)
- `crates/engine/src/denoise/session.rs` (1)
- `crates/engine/src/export.rs` (1)
- `crates/engine/src/export/params.rs` (2)
- `crates/engine/src/export/prepare.rs` (5)
- `crates/engine/src/model_download.rs` (9)
- `crates/engine/src/presets.rs` (1)
- `crates/engine/src/segment.rs` (21)
- `crates/engine/src/tests/lens_refresh.rs` (5)

### Lane D — UI: photo canvas, Edit, Masking, Crop, Info, presets and profiles

- `crates/ui-egui/src/panels/denoise.rs` (1)
- `crates/ui-egui/src/panels/detail.rs` (35)
- `crates/ui-egui/src/panels/detail/brush.rs` (2)
- `crates/ui-egui/src/panels/detail/filmstrip.rs` (2)
- `crates/ui-egui/src/panels/detail/look_ahead.rs` (2)
- `crates/ui-egui/src/panels/detail/masks.rs` (1)
- `crates/ui-egui/src/panels/detail/window.rs` (5)
- `crates/ui-egui/src/panels/edit.rs` (12)
- `crates/ui-egui/src/panels/edit/color_controls.rs` (2)
- `crates/ui-egui/src/panels/edit/curve.rs` (2)
- `crates/ui-egui/src/panels/edit/grading.rs` (2)
- `crates/ui-egui/src/panels/edit/sliders.rs` (5)
- `crates/ui-egui/src/panels/mask_effects.rs` (4)
- `crates/ui-egui/src/panels/mask_local_consumer_flow_tests.rs` (deleted by us, changed by official)
- `crates/ui-egui/src/panels/mask_overlay_options_flow_tests.rs` (deleted by us, changed by official)
- `crates/ui-egui/src/panels/masking.rs` (21)
- `crates/ui-egui/src/panels/presets.rs` (3)
- `crates/ui-egui/src/panels/profiles.rs` (8)
- `crates/ui-egui/src/panels/right.rs` (1)
- `crates/ui-egui/src/panels/right/crop.rs` (13)
- `crates/ui-egui/src/panels/right/crop_aspect_flow_tests.rs` (deleted by us, changed by official)
- `crates/ui-egui/src/panels/right/history.rs` (1)
- `crates/ui-egui/src/panels/right/info.rs` (7)
- `crates/ui-egui/src/panels/right/keywords.rs` (2)
- `crates/ui-egui/src/panels/right/shared_tool_overlay_flow_tests.rs` (deleted by us, changed by official)
- `crates/ui-egui/src/panels/scopes.rs` (1)
- `crates/ui-egui/src/space_hand.rs` (1)
- `crates/ui-egui/src/tests/canvas_keys.rs` (1)
- `crates/ui-egui/src/tests/masking.rs` (8)
- `crates/ui-egui/src/tests/masking_layout.rs` (1)
- `crates/ui-egui/src/widgets/slider.rs` (6)

### Lane E — UI shell: windows, menus, dialogs, side bars, shortcuts, state, language files, and the desktop app

- `apps/lightcraft/src/launch.rs` (1)
- `apps/lightcraft/src/main.rs` (1)
- `apps/lightcraft/src/platform.rs` (1)
- `crates/ui-egui/locales/cs.json` (1)
- `crates/ui-egui/locales/de.json` (1)
- `crates/ui-egui/locales/es.json` (1)
- `crates/ui-egui/locales/fi.json` (1)
- `crates/ui-egui/locales/fr.json` (1)
- `crates/ui-egui/locales/id.json` (1)
- `crates/ui-egui/locales/it.json` (1)
- `crates/ui-egui/locales/ja.json` (1)
- `crates/ui-egui/locales/ka.json` (1)
- `crates/ui-egui/locales/pl.json` (1)
- `crates/ui-egui/locales/pt-br.json` (1)
- `crates/ui-egui/locales/ru.json` (1)
- `crates/ui-egui/locales/sv.json` (1)
- `crates/ui-egui/locales/uk.json` (1)
- `crates/ui-egui/locales/vi.json` (1)
- `crates/ui-egui/locales/zh-hans.json` (1)
- `crates/ui-egui/locales/zh-hant.json` (1)
- `crates/ui-egui/src/app.rs` (5)
- `crates/ui-egui/src/app/frame.rs` (12)
- `crates/ui-egui/src/control.rs` (3)
- `crates/ui-egui/src/dialogs.rs` (10)
- `crates/ui-egui/src/dialogs/confirm.rs` (2)
- `crates/ui-egui/src/dialogs/export/core.rs` (1)
- `crates/ui-egui/src/dialogs/faces.rs` (1)
- `crates/ui-egui/src/dialogs/frame.rs` (1)
- `crates/ui-egui/src/dialogs/keymap.rs` (1)
- `crates/ui-egui/src/dialogs/rename.rs` (1)
- `crates/ui-egui/src/dialogs/settings.rs` (1)
- `crates/ui-egui/src/dialogs/settings/general.rs` (1)
- `crates/ui-egui/src/dialogs/settings/libraries.rs` (1)
- `crates/ui-egui/src/dialogs/settings/slide_templates.rs` (1)
- `crates/ui-egui/src/dialogs/updates_ui.rs` (3)
- `crates/ui-egui/src/export_task.rs` (7)
- `crates/ui-egui/src/headless.rs` (6)
- `crates/ui-egui/src/headless/tests.rs` (2)
- `crates/ui-egui/src/icons.rs` (3)
- `crates/ui-egui/src/lib.rs` (5)
- `crates/ui-egui/src/menus.rs` (1)
- `crates/ui-egui/src/menus/menubar.rs` (5)
- `crates/ui-egui/src/menus/menubar/tests.rs` (1)
- `crates/ui-egui/src/menus/run.rs` (5)
- `crates/ui-egui/src/menus/ui_commands.rs` (6)
- `crates/ui-egui/src/panels.rs` (3)
- `crates/ui-egui/src/panels/activity.rs` (3)
- `crates/ui-egui/src/panels/bottombar.rs` (2)
- `crates/ui-egui/src/panels/bottombar/copy_paste_flow_tests.rs` (1)
- `crates/ui-egui/src/panels/bottombar/pick_flow_tests.rs` (2)
- `crates/ui-egui/src/panels/compare.rs` (2)
- `crates/ui-egui/src/panels/filterbar.rs` (5)
- `crates/ui-egui/src/panels/grid.rs` (1)
- `crates/ui-egui/src/panels/left/albums.rs` (2)
- `crates/ui-egui/src/panels/left/keywords.rs` (1)
- `crates/ui-egui/src/panels/left/local.rs` (6)
- `crates/ui-egui/src/panels/map.rs` (1)
- `crates/ui-egui/src/panels/strip.rs` (1)
- `crates/ui-egui/src/panels/topbar.rs` (4)
- `crates/ui-egui/src/shortcuts.rs` (13)
- `crates/ui-egui/src/state.rs` (11)
- `crates/ui-egui/src/state/dialog.rs` (2)
- `crates/ui-egui/src/state/settings.rs` (2)
- `crates/ui-egui/src/state/view.rs` (1)
- `crates/ui-egui/src/tests.rs` (8)
- `crates/ui-egui/src/tests/activity.rs` (2)
- `crates/ui-egui/src/tests/drop_import.rs` (1)
- `crates/ui-egui/src/tests/keymap.rs` (1)
- `crates/ui-egui/src/tests/map_keys.rs` (1)
- `crates/ui-egui/src/tests/mode_dropdowns.rs` (1)
- `crates/ui-egui/src/tests/panels.rs` (1)
- `crates/ui-egui/src/tests/titlebar.rs` (1)
- `crates/ui-egui/src/theme.rs` (2)
- `crates/ui-egui/src/widgets.rs` (1)
- `crates/ui-egui/src/widgets/tests_text_button.rs` (1)
- `crates/ui-egui/src/widgets/text_field.rs` (3)
