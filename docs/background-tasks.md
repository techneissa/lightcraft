# Long-running tasks and the activity stack

> **This fork (issue #295):** every task shows in the top-bar ring, none in a corner stack. The ring lists each task
> (name, what it is on, count) with ✕ for the ones that can stop, whether it is `background` or not; `background` is
> still reported by `activity.list` and `ui.inspect`. Read "stack" and "row" below as the ring's list and its lines.
> See `fork/activity-ring-only.md`.

Everything that takes a while runs off the UI thread and shows up in **one** place: the activity stack in the
top-left corner under the top bar (issue #345). Each task has a row with its name, a progress bar (a sweep while
the amount of work isn't known), the count and what it's working on, and ✕ if it can stop. Quitting asks first while
a task that can stop is running. Agents see the same list through `activity.list` / `activity.cancel`, and
`ui.inspect` reports it as `activity`.

Some work is not in the stack: **background work**, what the app does for the photo in front of you without a person
asking for each step or waiting on it: preparing photos (issue #198), AI model work for the photo being edited, model
loading and warm-up, and short checks (issue #276). It shows as a small ring in the top bar that fills with the tasks'
combined progress (a sweep while no total is known). Hovering the ring lists each task with its name, what it is on
(a model's name), percentage and count; a click opens the same list with ✕ for the ones that can stop. With none
running there is no ring. See [Background work](#background-work-the-ring).

The registry is `lightcraft_engine::activity` (`crates/engine/src/activity.rs`, `Session::activity`). The stack is
`crates/ui-egui/src/panels/activity.rs`. Every job that can last more than a moment uses it; **don't add a progress
window, panel or progress toast of your own**. A dialog may still show progress inline (the Synchronize Folder
dialog counts files while it scans), and a toast at the end saying what happened is fine. A view saying its pixels
aren't final isn't progress either: the loupe's "Rendering…" pill (`loupe:rendering`) marks a stand-in or an
out-of-date render on the photo itself, and the render behind it holds no row (a slider drag replaces it many times a
second).

## Adding a task

```rust
use lightcraft_engine::activity::{Cancel, Unit};

// when the job starts, with the cancel flag the worker already checks between files
let guard = app.session.activity.start("export", "Exporting", Cancel::Flag(cancel.clone()));
guard.progress(0, total as u64);

// every frame (or from the worker, through `guard.handle()`)
guard.progress(done as u64, total as u64);
guard.detail(&file_name);
```

- **Keep the guard for exactly as long as the job runs.** Put it in the struct the UI polls (`ExportTask`, `ScanTask`,
  `SyncRun`…), or move it into the worker thread. Dropping it removes the row, also when the worker panics, so a
  dead job never leaves a stuck bar. A worker that only reports progress takes a `TaskHandle` (`guard.handle()`,
  `Clone + Send`).
- **`kind`** is a stable camelCase id that agents filter by (`export`, `import`, `scan`, `sync`, `previews`,
  `download`, `faces`, `cache`, `focus`, `decode`, `saveMetadata`, `readMetadata`…). **`label`** is a short English name in sentence case ("Building previews"). The stack shows it
  translated, so add it to every catalog in `crates/ui-egui/locales/`.
- **Progress:** `progress(done, total)`. A `total` of 0 means the amount of work isn't known yet, and the bar sweeps.
  `set_unit(Unit::Bytes)` makes the count read "12 of 340 MB"; `Unit::Percent` reads "40 %". The default `Unit::Count`
  reads "3 of 25".
- **Detail:** what the job is on (a file name, a model's name). Detail set by engine code is a name, never a sentence.
  UI code may set translated text.
- **Cancel:**
  - `Cancel::Flag(Arc<AtomicBool>)` adopts the flag the job already checks. The row's ✕, `activity.cancel` and the
    job's own Cancel then all set the same atomic.
  - `Cancel::Yes`: the job polls `guard.is_cancelled()` itself.
  - `Cancel::No`: the job can't stop; it gets no ✕ and doesn't make Quit ask.
  - `set_cancellable(false)` for a phase that has to finish once started (a Lightroom import adding its photos).
- **Quiet periodic work** shows no row: the auto-import folder listing runs every few seconds through
  `tasks::spawn(.., None, ..)`.

## Waiting in line

Jobs that must not run side by side share a lane (`activity::Lane`; for now only the preview builds: Build Previews and
the background Build / Discard Smart Previews). A call that sets `queue: true` while its lane is busy does not fail:
`Activity::enqueue` keeps what it was asked (`Request`: the command and its parameters, with the photos written out)
and `Session::start_waiting` runs it, under the id it had in line, once the lane is free. The engine calls it after
every command and the app every frame. `activity.list` shows a waiting task after the running ones (`waiting`,
`place`, `lane`); the activity stack in the app draws only running tasks. `activity.cancel` takes a waiting task out
of the line, `activity.cancel {all: true}` empties it, and opening another library drops it: the photos it names
belong to the old one. At most `MAX_WAITING` (100) tasks wait. Without `queue` a call is refused while its lane is
busy, as before. A waiting task whose start fails (there is no smart previews folder any more, say) is logged and the next in line goes on.

Image exports wait their turn their own way (`crates/ui-egui/src/export_task.rs`, issue #2965), not in a lane. An
export prepares its photos when it is asked for and keeps them while it waits, so it exports them as they were then,
and it keeps waiting when another library is opened (it still protects the originals of the library it was asked in).
A lane keeps only the request and plans the work when it starts, and drops it on a library switch. A waiting export is
an ordinary row (`kind: "export"`, label "Waiting to export", `waiting: false`) that the activity stack draws with its
✕; `export.queued` in `ui.inspect` counts them. At most `MAX_WAITING` exports wait; one more is refused. Print to PDF
and contact sheets are refused while an export runs or waits.

## Background work: the ring

A task is **background** when it is short work for the photo in front of the person, or the app's own preparation, and
nobody starts it over many files and waits for it. The flag is set where the task starts, never by a list of kinds in
the UI:

```rust
let guard = session.activity.start_background("parsing", "Finding people parts", Cancel::Flag(cancel.clone()));
```

- `Activity::start_background` is `start` with the flag; `TaskInfo::background` (`activity.list`, `ui.inspect`) reports
  it, and a child row of a background batch is background too. From the UI, `tasks::spawn_background` does the same
  for a worker thread. The name `background` stays; read it as "shown in the ring".
- Marked today:
  - Preparation: previews ("Preparing photos in the background"), the face scan, "Finding people parts ahead",
    "Finding AI masks", the focus-point read (also Photo ▸ Read Focus Points), the full-size view and its read-ahead,
    the thumbnail-cache tidy, and the raw recheck when a library opens.
  - AI work for the photo being edited: faces and people parts (`retouch.faces`, `parsing`, `matting` for BiRefNet and
    Apple Vision, `selectPeople`, `portrait`), masks and fills (`segment`, "Selecting with SAM 3", `lama`,
    `findPeople` / `findWires`), the retouch steps (`retouch.depth`, `.backdrop`, `.wrinkles`, `.glare`).
  - Model loading and warm-up (SAM 3, Core ML, the fastest-unit test) and short checks ("Checking the GPU for faces",
    "Checking free disk space", the macOS colour check).
- **Check before marking:** ask whether a person starts it over many files and waits for it. If so it keeps its row.
  A task started under a batch row (`start_child`) follows its parent. One start shared by two paths takes the flag
  from the shorter one.
- **Not background:** jobs a person starts and waits for keep their row in the stack, with their ✕: export (all
  kinds), import, folder scan, synchronize, move, rename, merge, model and data downloads, AI Denoise, Learn My Edits,
  Match Look, Lightroom import, Edit In, Find Similar Photos, Build Previews and Build Smart Previews, and Find
  Missing Photos.
- **Choosing:** use `start_background` for work on the photo being edited, its model loading and short checks; use
  `start` for a long job over many files. When unsure, use `start`: a row is easier to dismiss than hidden work is to
  find.
- Background tasks still hold their guard, progress and cancel as above; only where they show differs. They show once
  they are 0.5 s old, like rows. The ring is `crates/ui-egui/src/panels/activity_ring.rs`.

## Batches: one row for a job over many photos

A job that works through many photos (AI Denoise, export) shows **one** row for the whole batch: "AI Denoise · 37 of 200 · about 6 min left · 2 failed".

```rust
let batch = session.activity.start_batch("denoise", "AI Denoise", Cancel::Yes);
batch.progress(0, photos as u64);        // the total; `item_done` keeps counting past a short one
batch.item_done();                       // a photo finished
batch.item_failed("IMG_2.CR3: why");     // a photo failed (counted in done too; the reason is kept)
let photo = batch.child("denoise", "AI Denoise"); // the photo in progress, under the batch
```

- **Counts:** `item_done` / `item_failed` count one photo each. A job that sets `progress(done, total)` itself counts
  a failure with `count_failed(why)` (it doesn't add to `done`).
- **Time left:** `etaMs` comes from the time per photo measured since the first one was done (a slow start, such as
  loading a model, doesn't stretch it). The stack words it ("about 6 min left").
- **Per-photo rows:** `child` (or `Activity::start_child(parent_id, ..)` from a worker that only has the id) puts a
  row under the batch. The stack folds them away ("Show each photo (3)"). A child of `child` shares the batch's cancel
  flag: ✕ on the batch stops them too.
- **The end:** dropping the batch's guard leaves a `BatchSummary` (`activity.list` → `finished`): done, failed, the
  first reasons, cancelled. The desktop app says it once ("AI Denoise: 198 done, 2 failed: IMG_2.CR3: why"), unless
  the job reports itself (`reports_itself()`: an export's own message).

## Examples in the code

| Job | Where | Shows how to |
|---|---|---|
| Export, contact sheet | `crates/ui-egui/src/export_task.rs` | adopt the job's flag; update the row each frame; an export is a batch that reports itself, its failures counted when it ends |
| Build Previews | `crates/engine/src/cmd/previews.rs` | move the guard into the worker thread |
| Slideshow export | `crates/engine/src/cmd/slideshow.rs`, `crates/engine/src/slideshow_export.rs` | an engine command that owns its worker and row; progress from the worker through a `TaskHandle`; results read back by command |
| Folder metadata save / read | `crates/engine/src/cmd/folder_metadata.rs` | a job that needs the session, so a per-frame pump (`folder.metadataPump`) does a few photos at a time and the row's flag stops it |
| Model downloads | `crates/engine/src/face_download.rs` | report progress through a `TaskHandle` in shared state |
| Lightroom catalog import | `crates/ui-egui/src/lightroom_import.rs` | stop being cancellable for a phase that must finish |
| Face scan | `crates/engine/src/cmd/face_recognize.rs` | a continuous job with no ✕, kept in session state |
| AI Denoise | `crates/engine/src/denoise.rs` (`denoise_track`) | a continuous queue shown as a batch while busy (photos counted since it was last idle), the running photo's tiles as its child; ✕ empties the queue and holds those photos until asked for again |
| Find Missing Photos (also on Other Drives) | `crates/ui-egui/src/tasks.rs` | a generic background task with a row (`kind: Some(..)`) |
| Show in File Manager, Open Log Folder, a sidebar folder's Show in File Manager (Linux) | `crates/ui-egui/src/menus/files.rs` | a generic background task (`tasks::spawn`, kind `revealFiles`, `Cancel::No`) around a blocking D-Bus call and opener; the row ends when the reveal helper returns (D-Bus answered, or the opener exited or outlived a short grace); only failures the helper reports in that time are toasted, and so is a fallback that opened one folder while other photos are elsewhere |
| Reload from Disk | `crates/ui-egui/src/reload.rs`, `crates/engine/src/cmd/reload.rs` | a command split into plan / probe / apply so the app reads the files on a worker thread (`tasks::spawn_tracked`: progress and `Cancel::Flag`); the result is committed through `Session::execute_fn` (undo step, save, XMP auto-write), and dropped for a family and file a later-started reload has already updated (a superseded read still fills missing metadata on selected photos whose recorded content hash matches the bytes it read); `wait: true` runs it in place |
| Find Similar Photos | `crates/ui-egui/src/find_similar.rs`, `crates/engine/src/cmd/similar.rs` | a command split into plan / measure / apply, whose reads are kept when it is stopped; a control request is answered when it ends (`Outcome::Later`) |
| Looking up lens profiles | `crates/ui-egui/src/lens_db.rs`, `crates/engine/src/cmd/lens_refresh.rs` | One `lensLookup` row counts files across batches. Cancellation stops new reads. Each completed batch enters the catalog journal without an undo step. |
| Reading focus points | `crates/engine/src/focus_scan.rs` | a worker paced by the UI's per-frame pump (`focus.pump {pace}`); `Cancel::Flag`; commits in batches without undo steps |
| Auto Settings | `crates/ui-egui/src/auto_settings.rs`, `crates/engine/src/cmd/develop.rs` | a command split into prepare / run / apply: the app reads each target's thumbnail source and runs `auto_tone` on a worker (`tasks::spawn_tracked`: progress per photo, `Cancel::Flag`; a cancel applies nothing); the result is refused when the library, the commit count or a target's settings changed meanwhile (an undo or a live edit changes settings without a commit), else committed as one "Auto" `Op::Batch` through `Session::execute_fn` (undo step, save, XMP auto-write); a photo that can't be read is left out and counted in the toast; CLI, MCP and scripts run the engine's inline command |
| Convert Negative of several photos, Measure Selection as a Roll | `crates/ui-egui/src/negative_task.rs`, `crates/engine/src/cmd/negative.rs` | a command split into plan / run / apply (`ConvertPlan`, `RollPlan`): the app snapshots each frame's read and settings, reads and measures the scans on a worker (`tasks::spawn_tracked`: kinds `convertNegatives` and `measureRoll`, progress per frame, `Cancel::Flag` checked between frames; a stop writes nothing); `apply` refuses when the library, the commit count or a frame's settings changed meanwhile, else commits one undo step through `Session::execute_fn`; `wait: true` and the CLI and scripts without a window run the command in place (an MCP call to an open window gets the pending answer: it adds no `wait`) |

## Testing

Assert the row (`session.activity.list()`: kind, label, total, `cancellable`), that `activity.cancel(id)` stops the
job, and that the row is gone once the job ends. `crates/ui-egui/src/tests/activity.rs` has the helpers, and the
job-specific tests show the pattern (`tests_sync.rs`, `export_task.rs`, `tests_denoise.rs`…). A row only appears
on screen once its task is 0.5 s old, so tests that click its ✕ click the ring (`icon:activityRing`) and wait for `activity:cancel:<id>` first.
