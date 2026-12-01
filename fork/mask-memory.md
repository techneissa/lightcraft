# Mask memory

List: masks, brushing and zoom hold each mask's alpha once, a zoom window's GPU stages go when the window leaves the screen, and `ui.inspect` → `memory` shows what each view's GPU stages hold, part by part (issue #402). Branch `perf/402-mask-memory`.

## What it does

- **Each mask's alpha is held once.** A GPU render evaluates its masks into one stack of planes (the buffer the finish stage reads), and a render that keeps nothing (the full-size picture, export) copies none out. One copy is left: a render with Decontaminate on a mask copies the whole stack once more to append the edges after it, because the finish stage reads both from one buffer.
- **Only costly alphas are kept, cut to their rows (issue #413).** A view keeps (`masks::AlphaStore`) only the alphas that cost more than one kernel pass to make again: brush, Auto Mask, colour range, AI selections, Refine Edges, anything the CPU evaluates. Gradients and luminance ranges (one `shape` pass, no Refine Edges) are evaluated again on each render. A kept alpha is a buffer of its own, copied out of the render's stack (`Kept { plane, at, buf }`), so the stack goes with the render; a mask of brush strokes the device stamped (not inverted, no Refine Edges) is cut to the rows its strokes' boxes reach (`Reach`, `Rows`; subtract and intersect parts keep the rows, add parts join theirs), and so is each brush part (`BrushPart::rows`). The stack is zeroed, so pasting the rows back gives the same values. Earlier windows' alphas (pan back, zoom back, issue #175) keep the caps (`KEPT_ALPHAS`, `KEPT_ALPHA_BYTES` = 384 MiB; 96 MiB made a Fit drag's rest render rebuild most brush masks), now counted per kept alpha; a pan's earlier windows go with their window (`drop_windowed`, `trim_other_geo`).
- **A zoom window's stages go with the idle trim.** When the idle trim runs and no zoom window is on screen (30 s without renders while a zoom window is kept at Fit, as its texture or, after an edit at Fit dropped the texture, as its stages only; 3 s otherwise), the `Region` and `RegionBefore` stage caches are dropped with the GPU copy of the original they are cut from. Before, they stayed until the next zoom (about 1 GB at 1:1 on a 33 MP raw with 12 masks). The loupe's own stages stay, for the next edit.
- **The overlay's tint keeps its texture (issue #436).** A tint made again (another mask, colour, view, a pan or a new zoom window) goes into the texture the slot had (`MaskTints::show`, `reuse`), not a new one. egui frees a dropped texture only once a frame reaches the screen, so while the window was covered every old tint stayed in GPU memory: after the session below, 1.8 GB of the 3.3 GB at rest. The general cause, frees that wait for a shown frame, is in egui-wgpu (issue #379).
- **Diagnostics.** `ui.inspect` → `memory.stageCaches.views` lists each view's GPU stages by part (`images`, `planes`, `source`, `alphas`, `otherAlphas`, `brushes`, `host`, `other`; `GpuStages::parts`, `lightcraft_gpu::stage_parts`), and `memory.gpu.peak` is the most device bytes allocated at once since launch.

## How it was measured

Release builds on a test Mac, one run each, other lanes building. The app ran with `--control`, a fresh profile and library, the window at 1600 × 1000 points (Retina), on the corpus A7 V raw (`arw-sony-ilce-7m5.arw`, 7008 × 4672). A script added 12 masks (5 brush masks of 4 strokes each with an erase, 2 linear, 2 radial, a luminance range, a colour range, Sky), zoomed to 100 % and 200 % with pans and strokes there; then 40 pans with a stroke each; then mask slider ticks, effect changes and 5 new masks at Fit and at 100 %; 60 s idle after each round. Strokes went through `mask.brushStroke` (the control channel's pointer drags did not paint in a window without focus). SAM 3 was kept out (`LIGHTCRAFT_SAM3_DIR` set to an empty folder): with the Masking panel open it loads at the first pause and adds about 2.2 GB (Core ML surfaces about 1 GB, its GPU buffers about 1.2 GB) to every reading, at a time that varies from run to run. The footprint is `footprint -p`, sampled every second.

| | Before | After |
| --- | ---: | ---: |
| Highest footprint, whole session | 8.9 GB | 7.4 GB |
| Highest GPU buffers at once (the full-size picture's render, 17 masks) | 6.7 GB | 5.2 GB |
| After the zoom round, 60 s idle | 2.68 GB | 1.78 GB |
| After the pans round, 60 s idle | 2.72 GB | 1.78 GB |
| GPU buffers after 60 s idle | 1.49–1.52 GB | 0.58 GB |
| Mask slider tick, render, median (Fit / 100 % brush / 100 % linear) | 69 / 46 / 54 ms | 44 / 41 / 55 ms |

What the views held at 200 % (before): the zoom window's stages 0.9–1.0 GB (alphas 222, earlier windows' alphas 148, brush parts 89, images 281, planes 187 MB) and the loupe's 0.53 GB (alphas 166, brush parts 66, images 216, planes 83 MB), the GPU copy of the original 374 MB, the CPU original 374 MB, preview sources 200 MB.

### The session script (issue #436)

`fork/rest-memory.py` runs the session and reports what the app holds and does at rest: it starts the app with a fresh profile and library, makes 12 masks (5 brush masks, 2 linear, 2 radial, a luminance range, a colour range, and Subject, which uses BiRefNet and BiRefNet Matting; `--no-ai` leaves it out), zooms to 100 % and 200 % with 4 pans and a stroke each, 12 more pans with a stroke, mask slider ticks, back to Fit. After `--idle` seconds alone it records the CPU and GPU time over 30 s, `footprint -v` and `vmmap --summary` by category, `ui.inspect` → `memory`, the AI mask's loaded models, and the footprint again after a windowed screenshot (what waited for a shown frame). The file's docstring says how to run it.

Release builds on a test Mac, the window covered by others, one run each, other builds running; rest = 60 s idle at Fit:

| | `custom` 9856fd773 | Tint keeps its texture |
| --- | ---: | ---: |
| Rest footprint, with the Subject mask | 3.31 GB | 1.52 GB |
| of which owned GPU memory (graphics) | 2.46 GB | 0.59 GB |
| of which Malloc Large (CPU original 374 MB, previews 200 MB, renders and thumbnails 112 MB) | 0.69 GB | 0.69 GB |
| Rest footprint, without it (the full-size picture's 234 MB of tiles built) | 3.77 GB | 1.86 GB |
| Still waiting for a shown frame | | 64 / 49 MB |
| GPU stages kept at Fit (alphas 200, images 100, brush parts 66, planes 33 MB) | 400 MB | 400 MB |
| AI models loaded at rest | none | none |
| CPU at rest | 0.11–0.16 % | 0.09–0.13 % |
| Highest footprint, with the Subject mask / without | 10.2 / 5.2 GB | 8.6 / 5.2 GB |

The app's threads all sleep at rest. Its GPU time read 0 % in one run and 13–28 % in two runs while macOS's screen capture (`replayd`) used 22 % of the GPU: time the system charged to the window, not work the app submitted (no render started, every thread asleep in `sample`).

## Not done

- The full-size picture (`ui-egui/src/full_picture.rs`) renders the whole 33 MP frame at once after each pause past Fit, and every mask's alpha is a full-size plane in it (4 bytes a pixel a mask: 132 MB each, 2.2 GB for 17). That render is the remaining peak (5.2 GB of GPU buffers). Its masks and finish stage now run band by band (`fork/mask-bands.md`, issue #406); its other stages are still whole (issue #411).
- SAM 3 (about 2.2 GB) stays loaded while the Masking panel is open in the front window (issue #353); BiRefNet Matting runs ahead on its own on some photos: on one private A7 V photo it loaded during the session and the app held about 3 GB more GPU-mapped memory while it stayed loaded.

## Branch

`perf/402-mask-memory`

## Own files

`fork/mask-memory.md`, `fork/tests.d/mask-memory.txt`, `fork/rest-memory.py`

## Hooks in official files

`crates/gpu/src/masks.rs` (`Kept`, `Rows`, `Reach`, `AlphaPart`, `with_earlier`, `brush_part`'s `keep` and rows, `stamp_stroke`'s rows, `evaluate` returns its `Reach`, `masks` returns the stack as `Arc<Buf>`, a test), `crates/gpu/src/render.rs` (`StageParts`, `GpuStages::parts`, `Cx::copy_range`, `masks.as_deref()`), `crates/gpu/src/decontam.rs` (`with_edges` takes and returns `Arc<Buf>`), `crates/gpu/src/lib.rs` (`stage_parts`, `GpuMemory::peak`), `crates/gpu/src/ctx.rs` (`HIGH`), `crates/engine/src/memory.rs` (`GpuUsage::peak`), `crates/ui-egui/src/render.rs` (`trim_when_idle`, `memory`), `crates/ui-egui/src/mask_tint.rs` (`reuse`, `tint_id`), `docs/control-protocol.md`.

## Tests

`fork/tests.d/mask-memory.txt`: a render keeps no gradient alpha and a brush's as its rows, and a slider tick after it draws what a render that keeps nothing draws (`masks::tests`); a zoom window's stage caches go with the idle trim and the loupe's stay (`render::stage_budget_tests`); a tint made again keeps its texture (`tests::mask_tint::a_tint_made_again_keeps_its_texture`).
