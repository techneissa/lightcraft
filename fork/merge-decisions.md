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
- Filter bar ▸ Type: the fork's searchable list, as the other filters (official's is a plain menu) (2026-12-13).
- A question or window the fork opens over Settings (a model download, LightCraft Updates) is a framework dialog
  (`dialogs::question`): an egui window lies behind the framework's dialogs and takes no clicks.
- No help line under a control whose label says what it does (Keep Color and Recolor lost theirs, 2026-12-02).

**Library and culling**
- Library upgrade backups: official's (one backup per upgrade, snapshot and log) (PR #518).
- Culling: both, as layers of one feature (fork eye checks and background run, official bursts and arranging).
- Smart previews: official uses one only while the original is offline; the fork's "edit from smart previews" source
  also stands in for photos without a camera profile.

**Menus** (after the 2026-12-01 merge, to keep View and Photo within 40 rows)
- The Map view: official's, starting Offline (`fork/map-view.md`).
- View ▸ Clipping holds the clipping items, View ▸ Map the Map view; Command Palette is in Edit, Book Preview in File;
  Update AI Masks, Remove Reflections and Learn My Edits are in Photo ▸ AI Tools.
