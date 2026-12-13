# Map view

## What it does

The Map view is the official app's since the official update of 2026-12-12; the fork's early copy of it (issue #4, `crates/map`) is gone. Left of the fork's are the Offline start and how the map sits among the fork's keys and menus.

- **This fork starts Offline, and a switch changes that.** The official app starts on OpenStreetMap; here a library with no saved tile source, or a damaged one, starts Offline: the map is grey with "Map tiles are off", and no tile server is asked. Settings ▸ Map ▸ **Start on OpenStreetMap** (off by default, kept with the app's settings in `ui.json`, `mapStartOnOsm`) makes every library with no saved source start on OpenStreetMap instead. A library's own saved source always wins, and choosing a source in Settings saves it for the library even when it is what the library already shows by default; a default is never written to `prefs.json`. On the grey map a small globe button, "Use OpenStreetMap", turns the switch on and loads tiles at once (this library then saves OpenStreetMap as its source).
- A source saved by the fork's earlier builds is still read (`map.rs`, test `the_forks_earlier_saved_sources_are_read`).
- Tiles are cached in the official folder, `~/Library/Caches/LightCraft/maptiles/`. The earlier builds' `map-tiles` folder is not read; it can be deleted.

## Branch

`feat/4-map-view` (the early copy), then the official update of 2026-12-12.

## Own files

None.

## Hooks in official files

- `crates/engine/src/map.rs`: the default and fallback tile source is Offline, or OpenStreetMap when `set_start_on_osm(true)`; `source_is_default` keeps a default out of `prefs.json` (`library.rs`), and `cmd/map.rs` restores it when a save fails.
- `crates/ui-egui`: `AppSettings::map_start_on_osm` (`state/settings.rs`, a settings-sync rule in `settings_sync/rules.rs`), handed to the engine in `app/prefs.rs`, the switch in `dialogs/settings/map.rs`, the globe button in `panels/map.rs` (`openstreetmap_button`, `use_openstreetmap`) and `Icon::Globe` in `icons.rs`.
- `crates/ui-egui/src/keybinds/model/conditions.rs` (`DECLARED`) and `keybinds/when/keys.rs` (the `view` value `map`): the Map view's keys share H, `\`, O, ⌘K, `=` and `-` with other commands by conditions (`view == map` / `view != map`), like the X and A pairs.
- `crates/ui-egui/src/menus/`: View ▸ Map is the Map view (`fork/merge-decisions.md`), beside the official Window ▸ Map.
- `docs/map.md`: the Offline start.
- Official tests that need a tile source pick OpenStreetMap first (`engine/src/tests/map.rs`, three tests).

## Tests

`cargo test -p lightcraft-catalog rules`, `cargo test -p lightcraft-engine --lib -- map location tracklog saved_locations prefs`, `cargo test -p lightcraft-ui-egui --lib -- map` (these never touch the network). `fork/tests.sh` has the lines.

The fork's own: `the_start_on_osm_switch_moves_a_default_source_and_never_a_chosen_one`, `the_grey_maps_globe_button_turns_the_setting_on`, `off_by_default_the_map_asks_no_tile_server`, `choosing_offline_in_settings_saves_it_for_the_library` (`ui-egui/src/tests/map_keys.rs`), `start_on_osm_decides_only_libraries_with_no_saved_source` (`engine/src/tests/prefs.rs`).

## When upstream merges

Take the official map; keep the hooks above. If techneissa wants OpenStreetMap on by default, drop all of it except the menu place and the key conditions.
