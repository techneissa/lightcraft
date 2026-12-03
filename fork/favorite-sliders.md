# Favourite sliders

## What it does

Right-click an Edit or Masks slider (its track, name or value) for Add to Favorites / Remove from Favorites. Each tab has one Favorites section above its adjustments (Edit: after the Profile row; Masks: above Adjust the Whole Mask) that holds its favourites as the real sliders: same values, same commands, and the slider stays in its own section too. Hidden while the list is empty. A greyed slider can be removed by right-clicking it. From the keyboard: the Menu key or Shift+F10 on a focused slider opens the same menu.

Two lists, kept apart: Edit's (any control of the develop schema, `UiState::edit_favorites`) and Masks' (a mask's whole-mask sliders: the local adjustments, Amount, Refine Edges, Decontaminate and the Lens Blur block, `UiState::mask_favorites`; they apply to whichever mask is selected). App preferences in `ui.json` (`editFavorites`, `maskFavorites`), synced with the other arrangements; not part of a photo's edit.

Commands: `favorites.set {tab: edit | masks, control, favorite?}` (without `favorite` it toggles), `favorites.get`.

## Hooks in official files

`widgets.rs` (`slider_named` calls `favorites::slider_menu`), `state.rs` (the two lists), `panels/edit.rs` (scope and section), `panels/masking.rs` (scope, section, `AMOUNT`/`REFINE` hoisted to constants), `panels/decontaminate.rs`, `menus/run.rs`, `menus/ui_commands.rs`, `settings_sync/{rules,plan}.rs`.

## Own files

`crates/ui-egui/src/favorites.rs`, `panels/edit/favorites.rs`, `panels/mask_favorites.rs`

## Tests

`favorites`: the lists survive saving and each tab keeps its own.
