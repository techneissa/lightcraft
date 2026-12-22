# Merge decisions: where the fork's version stays

techneissa's standing choices for places where the fork and official LightCraft do the same job. Read this before
every upstream merge (`/craftmerge`, `craftupdate`): a choice listed here is settled, so keep it and don't ask again.
Ask only about clashes not listed here, and add each answer as a new line.

## The rule

When both sides built the same feature (techneissa, 2026-12-01):
- Ours has more features and is stable: keep ours, remove theirs cleanly, port anything theirs has that ours lacks.
- Theirs is better: take theirs and drop ours.
- They do different jobs: keep both.
- Official tests that check the side that lost are changed to check the winner, or removed when they only test the
  removed feature; list each in the merge reply. Fork tests are never weakened.

## Settled

**Sliders and rendering**
- Slider strength and maths: the fork's (official's are too weak). Official's slider easing applies only to official
  processes V13/V14 (`finish::upstream_slider_easing`); test `the_fork_sliders_stay_stronger_than_upstreams_v13`.
- Process and catalog format numbers: the fork's are renumbered above official's at each merge
  (`fork_format::renumber_processes`, `fork/catalog-format.md`).
- Process 18 (official update of 2026-12-12): its hue-preserving curves and broader parametric curve are taken; its
  Whites is not. Whites, Contrast and Blacks stay the fork's, in the tone map, on every process.
- Processes 15 and 16 are the same on both sides (brush Flow, a stroke's one soft edge); only the fork also feathers
  Auto Mask strokes under 16.
- Noise Reduction Contrast: the fork's (`nr_keep`); official's copy of the same slider is removed.
- Sharpening: the fork's. Official's overshoot limit (#757) is not taken.
- Color Mixer, Color Grading and Highlights: the fork's on every process. Official's stages (`mixer_stage`,
  `grading_stage`, `hs_range`) stay in the tree, switched off in `crates/pipeline/src/official_stages.rs`; the CPU, the
  GPU and the targeted drag all ask it, so taking one is a change in that file alone.
- A process the fork already has never changes what it renders. When official widens one (it did with 18), the new part
  starts at the next number the fork does not have yet: the default base curve starts at 19.
- Processes 19 to 28: official's numbers and stages, with the fork's slider maths. Paint vignette (24): official's paint
  level with the fork's strength. Signed RAW noise (19) is off while a portrait is retouched.
- A spot sees what earlier spots drew (the fork's); official's spots read the untouched photo.
- Sony white balance under Camera Matching: official's, in Kelvin, from the camera's own values in the file.

**Masking**
- Mask overlay: one on/off switch for all masks (O or the eye), on for a new or picked mask, off while a mask slider
  moves; hovering a part row or pin still shows it (official). Not taken: official's per-mask O hiding, "a mask without
  settings shows by itself", and the 0.12 s stroke-to-photo live path.
- Number of masks: no limit. Official's cap (by image size) is not taken (2026-12-12).
- Painting a mask: the fork's live brush preview.
- Create New Mask: no Person / Background / Custom buttons; tiles in the order Subject, Background, People, Object,
  Sky, Describe, Brush, Linear, Radial, Luminance, Color; grey tile backgrounds, edge to edge, tight gaps; the
  icons-only view is one row that shrinks with the sidebar (#495, PR #527).
- Gradient guides (Radial, Linear, Recolor and Keep Color areas) show only while the pointer is over the photo, while
  dragging, or with keyboard focus (PR #530).
- SAM 3: Core ML first, official's graphics-card path as the fallback; "AI Masks Run On" lets techneissa pick (PR #516).
- BiRefNet / Matting: Automatic prefers the CPU for low memory unless it measures over 2.5× slower (PR #522).
- Person parts: no Forehead (PR #512); hovering a part tints it on the photo (PR #535).
- Masking panel: the fork's, whole. Official's regrouped panel (`mask_layout.rs`, New Mask toggle, overlay options
  popover) is not taken; its Show Mask Adjustments is a button in the fork's mask list.
- AI masks on paste and sync: the fork's (each photo finds its own, `fork/adaptive-masks.md`). Official's paste queue
  (`segment/paste.rs`) is not taken.
- Subject, Sky and Background: new masks are the fork's shapes; official's stored ones open and get proper names.
- Pen pressure and brush masks on the GPU: the fork's kernel.
- LUT profiles: official's, each render carries its own tables (`SourceInfo::profiles`); the fork's shared list
  (`lut::register`) is gone, and the residual look tells its tables apart by their content.

**Panels and controls**
- Remove panel: the fork's tool tiles; official's mode dropdown with "None" is not taken.
- Brush size: plain scroll pans, pinch or ⌘ + scroll zooms, ⌥ + scroll sizes, ⌥⇧ + scroll feathers, ⌃⌥-drag sizes.
  Official's plain-scroll sizing is not taken (PR #534).
- Tool-tab keys (E, M, H, R, crop and the rest) toggle: pressing a tab's key while it is open hides the tool panel;
  from elsewhere it opens that tab. Never "back to the previous tab".
- Renaming happens in place: only the name becomes a field, the row keeps every other control (PR #537).
- Background tasks: the fork's progress ring, not official's activity stack (`fork/activity-ring-only.md`).
- Export: official's format dropdown plus the fork's separate animated-GIF button (`button:exportAnimatedGif`).
- Point Color: official's place in Color Mixer (the fork's flyout is gone).
- Crop Suggestions: not shown (techneissa, 2026-12-22); the engine's commands stay. Official's `crop_suggestions.rs`
  stays as it is, without its `mod` line in `lib.rs`; its block in the Crop panel, its state in `Caches` and its four
  `crop_suggestions_…` tests in `tests/masking.rs` are not taken.
- Crop tool, Dragging moves: Frame is the default (techneissa, 2026-12-22). The primary button alone drags the crop or
  draws the level line, and no drag leaves a box thinner than 20 points on screen (`panels/detail/crop/fork.rs`).
- Filter bar ▸ Type: the fork's searchable list, as the other filters (official's is a plain menu) (2026-12-13).
- A question or window the fork opens over Settings (a model download, LightCraft Updates) is a framework dialog
  (`dialogs::question`): an egui window lies behind the framework's dialogs and takes no clicks.
- No help line under a control whose label says what it does (Keep Color and Recolor lost theirs, 2026-12-02).
- Crop panel: official's layout, with the fork's ratio menu (type to search) in it.
- Export queue: official's; a waiting export shows in the fork's ring.
- Preset groups are renamed in place, as presets are.
- Photo menu: at most 40 rows, so Match Look is in Photo ▸ AI Tools.
- Tool strip: the fork's (order, dragging, Portrait), on official's buttons; its menu has official's rows first, then the
  fork's. A click on the open tool's icon hides the panel; in a locked workspace the tool stays open.
- Bottom bar over a photo: when it is narrow the quick-filter button goes first, then the copy buttons, then the view row
  folds into its menu.
- Delete Permanently and Empty Recently Deleted: the fork's question, with official's Copy File Paths and Save Path List.
- Settings Sync: official's View, open-panel and size settings and its old-AMD check stay on one Mac; the rest syncs.
- Person page ▸ Show photos: official's, it opens the grid last on show (Photo or Square).
- Enter Full Screen on the Mac: official's ⌃⌘F.

**Library and culling**
- Library upgrade backups: official's (one backup per upgrade, snapshot and log) (PR #518).
- A library whose upgrade can't be written yet: the fork's rule. Nothing goes into its log until the upgrade is saved.
- Previews: official's single build at the standard size, plus the fork's look-ahead for the open photo.
- Failed thumbnails: official's limits on memory and retries.
- Culling: both, as layers of one feature (fork eye checks and background run, official bursts and arranging).
- Smart previews: official uses one only while the original is offline; the fork's "edit from smart previews" source
  also stands in for photos without a camera profile.

**Menus** (after the 2026-12-01 merge, to keep View and Photo within 40 rows)
- The Map view: official's, starting Offline (`fork/map-view.md`).
- View ▸ Clipping holds the clipping items, View ▸ Map the Map view; Command Palette is in Edit, Book Preview in File;
  Update AI Masks, Remove Reflections and Learn My Edits are in Photo ▸ AI Tools.
