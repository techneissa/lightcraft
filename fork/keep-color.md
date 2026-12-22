# Keep Color

List: Keep Color, an Edit panel section that keeps one or more picked colours and turns everything else black and white, with B&W mix, tint, amount, boost, a radial area and an ⌥ range view (issue #492). Branch `feat/492-keep-color`.

## What it does

- **Pick.** Sits right after Recolor in the Edit panel. An eyedropper picks a colour from the photo (read where Keep Color works, see Eyedroppers in `fork/color-swap.md`; ⇧-click adds more, up to 5 colours), alongside a swatch with colour picker and `#rrggbb` field per colour, `+ Color`, and `Clear`.
- **Which pixels.** Uses the shared OkLab colour matcher (`crates/pipeline/src/color_match.rs`, `crates/gpu/src/wgsl/color_match.wgsl` from #491): hue, chroma-over-lightness saturation, and lightness with independent widths, smoothstep fade, and neutral handling, taking the maximum keep weight across up to 5 picked colours. Runs in display-linear Rec.2020 right after Recolor and before the vignette on both CPU (`crates/pipeline/src/keep_color/mod.rs`) and GPU (`crates/gpu/src/wgsl/keep_color.wgsl`).
- **What Range reaches** (issue #574; one rule for Keep Color, Recolor and the Color Range mask, in `color_match.rs`).
  - Up to 50 Range narrows hue, saturation and lightness together. From 50 up it widens saturation and lightness a lot (four times at 100: light, dark, pale and strong versions of the colour) and the hue only to about the next colour family on each side (`FAMILY_REACH`, at most 44°; towards orange, red stops at 29°). **Hue Range** above 50 goes on to 80° on both sides (`HUE_REACH`), never to every hue.
  - Neutrals stay out at every range: a coloured pick takes no pixel below an OkLab chroma of 0.018 and all from 0.032 (`PIXEL_COLOURED`), a little more in the darkest tones, where noise is colour (`DARK_CHROMA`). For a pale or dark pick both follow its own chroma, so lavender finds lavender. A neutral pick takes neutrals by lightness and no pixel above 0.04 (`PIXEL_NEUTRAL`). A white more than about 10 % out of balance is as strong as lavender and can't be told from it.
  - The `hue` weight (weakly coloured edge pixels, Recolor only) reaches at most what it does at Range 50.
  - All limits are in the matcher's key words (`ColorMatch::words`): the CPU and the GPU run one formula.
- **Older edits.** Each user of the matcher stores `rule` (`MATCH_RULE`; a mask's Recolor `recolor_rule`), left out while 0. Without it an edit keeps the matching it was saved with. Adding, picking or changing a colour, or moving Range, Hue / Saturation / Lightness Range or Edge Softness, sets it (`settle_rule`, `controls::set`); copy, sync, presets and undo carry it. No new catalog format: the block is read leniently and an absent key is the old rule. A build from before it reads the library and draws such an edit with the old rule.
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
- `fork/parity-checklist.md`.

## What's New entry

### Range Stays in the Picked Color
- In Keep Color, Recolor and Color Range masks, a higher Range now reaches more light, dark, pale and strong versions of the picked color. White, gray, black and other colors stay out. Range in a mask's Recolor does the same.
- Hue Range still reaches into neighboring colors when you want that, but no longer into every color.
- Photos you edited before keep their look until you change one of that edit's colors or ranges.

## Tests

`fork/tests.d/keep-color.txt`: synthetic photo keeping red and making blue grey; radial oval keeping only one of two red patches; ⌥ view dimmed outside the oval; B&W mix, sepia tint, Amount, Boost, multiple colours, and section eye off; lenient JSON deserialization and empty Copy/Paste clearing target; all `keepColor.*` commands, save, undo, Copy/Paste, and 5-colour limit; Edit panel section, More, B&W Style, Tint preset, and ⌥ view; WGSL validation and GPU/CPU equivalence cases; Range 100 of eight hues in and out of the colour, and an edit saved before the rule (`color_match::tests`); when a saved edit takes the new rule (`keep_color_tests`).
