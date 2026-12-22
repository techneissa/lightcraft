//! The fork's additions to `journal.rs`, and the versions of its own catalog format ([`crate::fork_format`]).
//!
//! | Version | Change | Where |
//! |---|---|---|
//! | 13 | local camera profiles and macOS Colour (fork; its builds wrote them as 12 before 2026-11-08) | develop settings `profile.camera_colour = local` / `macos` (`CameraColour::{Local, Macos}`) and `profile.camera_profile` |
//! | 14 | edited camera / lens / exposure values (fork; written as 13 before 2026-11-08) | `Meta.exif` (`ExifOverrides`: `camera`, `lens`, `focal_mm`, `aperture`, `shutter`, `iso`), in `SetMeta` and `AddPhoto` bodies |
//! | fork 1 | the fork's own format name `lightcraft-catalog-fork` (2026-11-09) | nothing new: official 12 with the fork's 13 and 14 |
//! | fork 2 | develop edits and History saved as what changed (#77) | log records `patchDevelop`, `patchPush`, `patchHistory`, `patchBatch` ([`crate::journal_delta`]); `Photo.history` steps after the first as `{label, patch}` ([`crate::history_serde`]) |
//! | fork 3 | Match Look's residual Look (#90) | develop settings `look` (`ResidualLook`: `amount`, `lightness`, `cast`, `chroma`, `bands`), left out while empty |
//! | fork 4 | a mask's Decontaminate amount (#115) | `Mask.decontaminate` (develop settings), left out at 0 |
//! | fork 5 | Select People masks (#123) | `MaskShape::People` `face`, `seg`, `detail` and `edge` (develop settings), left out when empty; their grids go in the snapshot's shared grid table |
//! | fork 6 | Face Reshape (`fork/retouch-reshape.md`) | the `fork_retouch` block's `reshape` (`slimFace`, `jaw`, `chin`, `doubleChin`, `nose`, `forehead`, `eyeSize`), for every face and per face |
//! | fork 7 | Portrait Background: Blur, Swap and Clean Backdrop (#141) | `fork_retouch.global.background` `blur`, `swap`, `clean` and `with` (develop settings; the block is left out while it is the default) |
//! | fork 8 | the Portrait tab's Refine brush (#99) | develop settings `fork_retouch.refine` and `fork_retouch.faces[].refine` (`Refine`: per feature, strokes with `mode`, `points`, `size`, `feather`, `flow`, `strength`, `pressure`), left out while empty |
//! | fork 9 | Assisted Culling's eyes (`fork/ai-culling.md`) | `Analysis.eyes` (`Eyes`: `faces`, `main`, `closed`, `focus`), in `SetAnalysis` bodies and `Photo.analysis`, left out when not measured |
//! | fork 10 | the official format 13's Lens Blur (official update of 2026-11-12) | `DevelopSettings.lens_blur`, `Mask.adjust.lens_blur` |
//! | fork 11 | Relight (#288, `fork/relight.md`) | `DevelopSettings.fork_relight` (`amount`, `softness`, `warmth`, `x`, `y`, `depth`, `darken`, `wrap`), left out while default |
//! | fork 12 | Relight's several lights (#299, `fork/relight.md`) | `DevelopSettings.fork_relight` is `{lights: [{amount, softness, warmth, x, y, depth, wrap}], darken}` (up to 8 lights); a block of fork 11's shape reads as one light |
//! | fork 13 | Relight's gels, patterns and haze (#302, `fork/relight.md`) | each light in `DevelopSettings.fork_relight.lights` may hold `gelHue`, `gelStrength`, `pattern`, `patternScale`, `patternRotation`, `patternSoftness`, `haze`, each left out at its default; an older build drops them |
//! | fork 14 | Relight's light types (#300, `fork/relight.md`) | each light in `DevelopSettings.fork_relight.lights` may hold `kind` (`spot`, `sun`, `softbox`, `rim` or `fill`; left out for a point) and `spotAimX`, `spotAimY`, `spotAngle`, `spotEdge`, `sunAzimuth`, `sunElevation`, `boxWidth`, `boxHeight`, `boxRotation`, `rimWidth`, `fillNear`, each left out at its default; an older build drops them |
//! | fork 15 | Relight's Rim side (#319, `fork/relight.md`) | each light in `DevelopSettings.fork_relight.lights` may hold `rimAngle` and `rimSide`, each left out at its default (90 and 0); an older build drops them |
//! | fork 16 | Relight's shadows (#315, `fork/relight.md`) | each light in `DevelopSettings.fork_relight.lights` may hold `shadows` (0..100), left out at its default 0; an older build refuses the library |
//! | fork 17 | Relight's pattern openness (#316, `fork/relight.md`) | each light in `DevelopSettings.fork_relight.lights` may hold `patternOpen` (0..100), left out at its default 50; an older build refuses the library |
//! | fork 18 | Relight's beams through haze (#317, `fork/relight.md`) | each light in `DevelopSettings.fork_relight.lights` may hold `scatter` (Forward Scatter, 0..100) and `dust` (0..100), left out at their defaults (50 and 0); an older build refuses the library |
//! | fork 19 | Relight's low mist and distance fade (issue #331) | each light in `DevelopSettings.fork_relight.lights` may hold `mist`, `mistHeight` and `fade` (0..100), left out at their defaults (0, 30 and 0); an older build refuses the library |
//! | fork 20 | Relight's softbox aim (#335, `fork/relight.md`) | each light in `DevelopSettings.fork_relight.lights` may hold `boxAimH` and `boxAimV` (a softbox's tilt from straight in, degrees −80..80, towards the right and towards the bottom), left out at their default 0; an older build refuses the library |
//! | fork 21 | Relight's stage beams (#334, `fork/relight.md`) | each light in `DevelopSettings.fork_relight.lights` may hold `spotSharp` (0 or 1, a sharp-edged cone) and `source` (Visible Source, 0..100), left out at their default 0, and `spotAngle` may be as low as 2 (5 before); an older build refuses the library |
//! | fork 22 | Relight's underwater look (#333, `fork/relight.md`) | `DevelopSettings.fork_relight` may hold a `water` object (`amount`, `clarity`, `tint`, `shafts`, `caustics`, each left out at its default 0, 50, 0, 0, 0) beside `lights` and `darken`; an older build refuses the library |
//! | fork 23 | Relight's sun past an edge (#332, `fork/relight.md`) | each light in `DevelopSettings.fork_relight.lights` may hold `edgeGlow` (Edge Glow, 0..100) and `sunburst` (0..100), left out at their default 0; an older build refuses the library |
//! | fork 24 | Relight's rays in the sky (#330, `fork/relight.md`) | each light in `DevelopSettings.fork_relight.lights` may hold `skyRays` and `oppositeRays` (0..100), the rays' shape `rayCount` (3..60), `rayLength`, `rayWidth`, `rayVariation`, `rayDirection` (−180..180), `raySpread` (10..360), `raySoftness` and `rayBlocking`, `raysPlaced` (0 or 1), `raysX` and `raysY` (the rays' centre), each left out at its default (0, 0, 7, 60, 80, 80, 0, 360, 85, 60, 0, 0.5 and 0.1); an older build refuses the library |
//! | fork 25 | several Reflections boxes (#363) | develop settings `reflection.area` is a list when it holds two or more boxes (up to 32); one box or a mask is written as before; an older build refuses the library |
//! | fork 26 | Recolor (#460, `fork/color-swap.md`) | develop settings may hold `fork_color_swaps`, a list of up to 8 entries (`name`, `on`, `from` and `to` as `[r, g, b]` or null, `range`, `intensity`, `hue_range`, `sat_range`, `lum_range`, `softness`, `keep_lightness`), left out while empty; an older build refuses the library |
//! | fork 27 | the official format 14's bursts arranged by hand (official update of 2026-12-01) | `Analysis.rank`, left out while the burst is as culling made it |
//! | fork 28 | Keep Color (#492, `fork/keep-color.md`); Color Range tuning (#491) | develop settings may hold `fork_keep_color` (`colors` up to 5 `[r, g, b]`, `range`, `hue_range`, `sat_range`, `lum_range`, `softness`, `amount`, `boost`, `bw_mix`, `tint_color`, `tint_amount`, `area` with `center`, `rx`, `ry`, `angle`, `feather` and `invert`, the last left out while false and shared with Recolor's `fork_color_swaps[].area`), left out while at default; a `ColorRange` mask shape may hold `tuning` (`hueRange`, `satRange`, `lumRange`, `softness`, 0..100), left out on masks made before #491; an older build refuses the library |
//! | fork 29 | the official formats 15, 16 and 17 and the RGB channel mixer (official update of 2026-12-12) | `DevelopSettings.enhance.denoise_model`, `DevelopSettings.channel_mixer`, `Op::SetLensChecked`, `Photo.lens_checked`, `EmbeddedLens.source = chosen`; AI Denoise settings of an older library are pinned to the model it used |
//! | fork 30 | the official formats 18 to 27 (official update of 2026-12-22) | `Op::Relink.kind`, `Op::SetSourceWb`, `Photo.source_relative_wb`, `Negative.measure_border`, `EmbeddedVignette.k` as attenuation, `Filter.missing`, `HistoryStep.start`, `Op::SetSidecarReadProfile`, `Photo.sidecar_read_profile`, the film toning fields of `Negative`, `Meta.film_stock`, `Meta.film_camera`, `Meta.film_lens`, `Op::SetAlbumPhotoOrder`, `Album.photo_order`, `Photo.dng_origin`, `Op::SetDngOrigin`; until a library left in an older format is upgraded, what its readers can't replay waits ([`Journal::needs_snapshot_for`]) or is written under a tag they refuse |

use super::{Journal, LOG, SNAPSHOT, SnapHeader, io, line_of};
use crate::Result;
use crate::fork_format::{Header, VERSION};
use crate::journal_delta::LogOp;

pub(super) fn encode_log(seq: u64, rec: &LogOp) -> String {
    line_of(seq, &serde_json::to_string(rec).unwrap_or_default())
}

/// The number of format `h` as [`LoadReport::upgraded_from`] gives it.
pub(super) fn version_of(h: Header) -> u32 {
    match h {
        Header::Older { version, .. } => version,
        Header::Current => VERSION,
    }
}

/// How the names of kept files and the messages say format `h`: `v<N>` for an official (`lightcraft-catalog`)
/// format, `fork<N>` for one of the fork's own (fork, `fork/catalog-format.md`), so two formats of one number never
/// share a name.
pub(super) fn format_label(h: Header) -> String {
    match h {
        Header::Older { fork: false, version } => format!("v{version}"),
        Header::Older { fork: true, version } => format!("fork{version}"),
        Header::Current => format!("fork{VERSION}"),
    }
}

/// How the header of the snapshot `bytes` reads ([`crate::fork_format::check`]); `None` when it can't be read, or is
/// not one this build reads.
pub(super) fn header_of(bytes: &[u8]) -> Option<Header> {
    let h: SnapHeader = serde_json::from_slice(bytes).ok()?;
    crate::fork_format::check(&h.format, h.version).ok()
}

/// What [`Journal::open`] read but couldn't load.
pub(super) struct Lost {
    /// Where real damage starts in the log (a bad record followed by good ones).
    pub(super) damaged_at: Option<usize>,
    /// Records that didn't apply.
    pub(super) failed: usize,
    /// Histories cut short in the log's records and in the snapshot.
    pub(super) log_cut: usize,
    pub(super) snap_cut: usize,
    pub(super) snapshot_seq: u64,
}

/// Whether the log of a snapshot with `header` names Relight's first form (one light's numbers in one object): one under a
/// fork 11 or older snapshot, or an official or legacy one. Fork 12 wrote the lights list, so its patches name `lights` and
/// replay as they are.
pub(super) fn log_names_relight_first_form(header: Option<crate::fork_format::Header>) -> bool {
    matches!(header, Some(crate::fork_format::Header::Older { fork, version }) if !fork || version <= 11)
}

impl Journal {
    /// After loading: keep a copy of what didn't load (`catalog.log.damaged-<seq>`,
    /// `catalog.snap.damaged-<seq>`) before a snapshot replaces it, so it isn't lost on the next
    /// save. Returns the copies' names.
    pub(super) fn keep_what_did_not_load(&mut self, lost: &Lost, log: &[u8], snap: Option<&[u8]>) -> Result<Vec<String>> {
        let mut kept = Vec::new();
        if lost.damaged_at.is_some() || lost.failed > 0 || lost.log_cut > 0 {
            let name = format!("{LOG}.damaged-{}", self.seq);
            self.store.write_atomic(&name, log).map_err(io)?;
            match lost.damaged_at {
                Some(at) => log::warn!("catalog log damaged at byte {at}; kept as {name}; state recovered up to op {}", self.seq),
                None => log::warn!("catalog log: {} record(s) not applied, {} History cut short; kept as {name}", lost.failed, lost.log_cut),
            }
            kept.push(name);
        }
        if lost.snap_cut > 0
            && let Some(bytes) = snap
        {
            let name = format!("{SNAPSHOT}.damaged-{}", lost.snapshot_seq);
            self.store.write_atomic(&name, bytes).map_err(io)?;
            log::warn!("{SNAPSHOT}: {} History cut short; kept as {name}", lost.snap_cut);
            kept.push(name);
        }
        Ok(kept)
    }

    /// After loading, when no snapshot reset the log: cut its torn end (`good_end` of `len`
    /// bytes is whole) or end its last line. After a failed upgrade the file stays as it was and
    /// the first append cuts the torn end.
    pub(super) fn end_log(&mut self, good_end: usize, len: usize, needs_newline: bool, upgrade_failed: bool) -> Result<()> {
        if good_end < len && upgrade_failed {
            self.tail_dirty = true;
        } else if good_end < len {
            log::warn!("catalog log: dropped a torn final record ({} bytes)", len - good_end);
            self.store.truncate(LOG, good_end as u64).map_err(io)?;
        } else if needs_newline {
            self.store.append(LOG, b"\n").map_err(io)?;
            self.log_bytes = good_end as u64 + 1;
            return Ok(());
        }
        self.log_bytes = good_end as u64;
        Ok(())
    }

    /// Whether the snapshot on disk is still of an older format because rewriting it failed when the library
    /// opened. [`Journal::append`] then refuses (a log under it would mix two formats); the caller writes a snapshot
    /// ([`Journal::snapshot_with_unlogged`]) to carry on, which also saves the ops it holds back.
    pub fn upgrade_pending(&self) -> bool {
        self.upgrade_pending
    }

    /// The official level of the older format the library's files are still in (`None`: this build's format): the
    /// newest official format a reader of them replays ([`crate::fork_format::official_level`]).
    pub(super) fn behind_level(&self) -> Option<u32> {
        self.behind.map(crate::fork_format::official_level)
    }
}
