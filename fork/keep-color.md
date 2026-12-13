# Keep Color

List: Keep Color, an Edit panel section that keeps one or more picked colours and turns everything else black and white, with B&W mix, tint, amount, boost, a radial area and an ⌥ range view (issue #492). Branch `feat/492-keep-color`.

## What it does

- **Pick.** Sits right after Recolor in the Edit panel. An eyedropper picks a colour from the photo (read where Keep Color works, see Eyedroppers in `fork/color-swap.md`; ⇧-click adds more, up to 5 colours), alongside a swatch with colour picker and `#rrggbb` field per colour, `+ Color`, and `Clear`.
- **Which pixels.** Uses the shared OkLab colour matcher (`crates/pipeline/src/color_match.rs`, `crates/gpu/src/wgsl/color_match.wgsl` from #491): hue, chroma-over-lightness saturation, and lightness with independent widths, smoothstep fade, and neutral handling, taking the maximum keep weight across up to 5 picked colours. Runs in display-linear Rec.2020 right after Recolor and before the vignette on both CPU (`crates/pipeline/src/keep_color/mod.rs`) and GPU (`crates/gpu/src/wgsl/keep_color.wgsl`).
- **Range, Amount, Boost and More.** Main sliders: **Range** (0..100, default 50), **Amount** (0..100, default 100 = full grey, lower keeps some colour in the rest), and **Boost** (0..100, default 0, adds saturation to the kept colours only). Under **More**: **Hue / Saturation / Lightness Range**, **Edge Softness**, and **Area** (**Whole Photo** or **Radial**, an oval drawn and dragged on the photo with a **Feather** slider, reusing `SwapArea` / `AreaK`: inside the oval the picked colours stay in colour, outside it everything is black and white), and **Invert** (swaps them: colour outside the oval, black and white inside; saved as the area's `invert`, left out while false, so older edits read the same). Each kept colour has its own eyedropper beside its swatch (`keepColor.pick` with its `index`; the on-canvas tool `keepColorPick:<i>`), and More and B&W Style are collapsible rows like Relight's Advanced.
- **B&W Style.** Under **B&W Style**: an 8-band **B&W Mix** (Red through Magenta, −100..100, matching Color Mixer's B&W weights) and **Tint** (`None`, `Sepia`, `Cool`, or any custom colour via swatch / `#rrggbb`, with **Tint Strength** 0..100), applied only to the desaturated part.
- **⌥ view.** Holding ⌥ over the kept colour swatches, Range, the widths, Edge Softness (or while dragging them), or over the photo while Keep Color is open shows `Overlay::KeepColorRange`: kept pixels in full colour, the rest dimmed and grey, with an amber glow along the fade.
- **Settings.** `DevelopSettings::keep_color`, JSON key `fork_keep_color` (omitted while at default, read leniently, capped at 5 colours). Saved with the edit, undoable, carried by Copy / Paste, Sync, presets and Auto Sync (`SettingsGroup::KeepColor`, ticked by default). Section eye `keepColor` switches the whole stage off. Fork catalog format 28 (27 is the official update of 2026-12-01).
- **Commands.** `keepColor.pick {x, y, add?, index?, photo?, edge?}`, `keepColor.set {colors?, range?, amount?, boost?, hueRange?, satRange?, lumRange?, softness?, bwMix?, tintColor?|null, tintAmount?, area?|null}`, `keepColor.addColor {color}`, `keepColor.removeColor {index}`, `keepColor.clear {}`, `keepColor.get {}`, plus `develop.set` controls `keepColor.{range,amount,boost,hueRange,satRange,lumRange,softness,tintAmount}` and `keepColor.bw.{red,orange,yellow,green,aqua,blue,purple,magenta}`. `section.keepColor` opens the section.

## Branch

`feat/492-keep-color`, from `feat/491-shared-colour-matcher`.

## Own files

`crates/develop/src/keep_color.rs`, `crates/pipeline/src/keep_color/` (`mod.rs`, `tests.rs`), `crates/gpu/src/wgsl/keep_color.wgsl`, `crates/engine/src/cmd/keep_color.rs`, `crates/engine/src/cmd/keep_color_tests.rs`, `crates/ui-egui/src/panels/edit/keep_color.rs`, `crates/ui-egui/src/panels/detail/keep_color_area.rs`, `fork/keep-color.md`, `fork/tests.d/keep-color.txt`

## Hooks in official files

- develop: `lib.rs` (`keep_color`, `effective`, `reset_section`, `to_json_for_merge`), `settings.rs` (`keep_color`), `controls.rs` (`Section::KeepColor`, 16 controls), `presets.rs` (`SettingsGroup::KeepColor`).
- pipeline: `lib.rs` (`pub mod keep_color`), `finish.rs` (`FinishParams::keep_color`), `visualize.rs` (`Overlay::KeepColorRange`).
- gpu: `params.rs` (`KC_N`, `KC_VIEW`, `KC_M`, `KC_P`, `KC_BW`, `KC_AREA`, `KC_AFF`, `KC_ACC`), `ctx.rs` (`keep_color.wgsl`, `MATCH_WORDS`, `KC_BOOST_SCALE`), `wgsl/finish.wgsl` (`keep_color_stage`), `tests/it/equivalence.rs`.
- catalog: `fork_format.rs`, `journal.rs`, `tests_format_version.rs` (format 28), `fork/catalog-format.md`.
- engine: `cmd.rs`.
- ui-egui: `panels/edit.rs`, `panels/edit_sections.rs` and its tests (`EditSection::KeepColor`), `panels/detail.rs`, `panels/detail/eyedropper.rs`, `space_hand.rs`, `state.rs` (`keep_color_peek`), `menus/ui_commands.rs` (`section.keepColor`), `control_help.rs`.
- `docs/parity-checklist.md`.

## Tests

`fork/tests.d/keep-color.txt`: synthetic photo keeping red and making blue grey; radial oval keeping only one of two red patches; ⌥ view dimmed outside the oval; B&W mix, sepia tint, Amount, Boost, multiple colours, and section eye off; lenient JSON deserialization and empty Copy/Paste clearing target; all `keepColor.*` commands, save, undo, Copy/Paste, and 5-colour limit; Edit panel section, More, B&W Style, Tint preset, and ⌥ view; WGSL validation and GPU/CPU equivalence cases.
