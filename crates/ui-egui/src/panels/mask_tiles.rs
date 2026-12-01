//! The Create New Mask tiles' layout (fork feature, issues #26 and #495). With labels: the tiles share the side bar's
//! whole content width in as many columns as fit with tight [`GAP`] spacing, never with one tile alone on the last row.
//! Icons only: one row of square tiles spanning the full content width, shrinking the gap at narrow widths and wrapping
//! only when a tile would drop below a usable click target. `masking.rs` draws the tiles with it.

/// Space between tiles (horizontal and vertical).
pub const GAP: f32 = 4.0;
/// Room left and right of a tile's label.
pub const PAD: f32 = 2.0;
/// The narrowest tile with labels (its icon and focus ring).
const TILE_MIN: f32 = 24.0;
/// The label sizes tried, largest first: a label shrinks a little before a column is dropped.
const SIZES: [f32; 6] = [10.5, 10.0, 9.5, 9.0, 8.5, 8.0];
/// More columns than this only with labels at the largest size: a wide side bar doesn't shrink them.
const SHRINK_UP_TO: usize = 6;
/// Smallest gap between icon-only tiles when the side bar is narrow.
const ICON_GAP_MIN: f32 = 2.0;
/// Square tile side on one row at which the gap widens back up to [`GAP`].
const ICON_GAP_GROW: f32 = 22.0;
/// Preferred minimum square tile side when wrapping to a second row.
const ICON_TARGET: f32 = 20.0;
/// Narrowest square icon-only tile on one row before wrapping to a second row.
const ICON_MIN: f32 = 18.0;

/// Even tile width for `n` columns in `width` with `gap` between them, rounded down to 1/64 pt so `n` tiles plus
/// their gaps never exceed `width` by a floating-point rounding step.
fn room_with_gap(width: f32, n: usize, gap: f32) -> f32 {
    (((width - (n as f32 - 1.0) * gap) / n as f32) * 64.0).floor() / 64.0
}

/// Even tile width for `n` columns in `width` with [`GAP`] between them.
fn room(width: f32, n: usize) -> f32 {
    room_with_gap(width, n, GAP)
}

/// Columns, tile width and label size of the grid of `count` tiles in `width`, `label(size)` being the widest word of
/// any label at a font size (labels wrap between words). The most columns (one count that would leave a single tile on
/// the last row is skipped) whose tiles hold that word at a size down to 8 pt; the tiles share the whole width. In a
/// panel too narrow even for that, the fewest columns without a lone tile, their words breaking.
pub fn layout(width: f32, count: usize, label: impl Fn(f32) -> f32) -> (usize, f32, f32) {
    for n in (2..=count).rev() {
        if count % n == 1 {
            continue;
        }
        let w = room(width, n);
        let sizes = if n > SHRINK_UP_TO { &SIZES[..1] } else { &SIZES[..] };
        for &size in sizes {
            if w >= (label(size) + 2.0 * PAD).ceil().max(TILE_MIN) {
                return (n, w, size);
            }
        }
    }
    let n = if count % 2 == 1 { 3 } else { 2 };
    (n, room(width, n).max(TILE_MIN), SIZES[SIZES.len() - 1])
}

/// Columns, square tile side and gap of the icons-only view: all `count` in one row spanning `width` (shrinking the
/// gap from [`GAP`] down to [`ICON_GAP_MIN`] at narrow widths to hold [`ICON_TARGET`] tiles), wrapping to a second
/// row (never with one tile alone on the last row) only when one row would drop below [`ICON_MIN`].
pub fn icons(width: f32, count: usize) -> (usize, f32, f32) {
    let count = count.max(1);
    if count == 1 {
        return (1, width.max(ICON_MIN), GAP);
    }
    let one_row_gap = if width.is_finite() {
        let raw = (width - count as f32 * ICON_GAP_GROW) / (count - 1) as f32;
        ((raw.clamp(ICON_GAP_MIN, GAP)) * 64.0).floor() / 64.0
    } else {
        GAP
    };
    let one_row_w = room_with_gap(width, count, one_row_gap);
    if one_row_w >= ICON_MIN {
        return (count, one_row_w, one_row_gap);
    }
    for n in (2..count).rev() {
        if count % n == 1 {
            continue;
        }
        let w = room_with_gap(width, n, GAP);
        if w >= ICON_TARGET {
            return (n, w, GAP);
        }
    }
    let n = if count % 2 == 1 { 3.min(count) } else { 2 };
    (n, room_with_gap(width, n, GAP).max(ICON_MIN), GAP)
}

#[cfg(test)]
mod tests {
    use super::*;

    // "Background": 59 pt at 10.5 and, as every label, growing with the size
    fn background(size: f32) -> f32 {
        size * 5.6
    }

    #[test]
    fn no_tile_is_left_alone_on_the_last_row() {
        for width in (100..900).step_by(7) {
            let (n, ..) = layout(width as f32, 11, background);
            assert!(11 % n != 1, "{width}: {n}");
            let (ic, ..) = icons(width as f32, 11);
            assert!(11 % ic != 1, "icons {width}: {ic}");
        }
    }

    #[test]
    fn the_tiles_fill_the_width_and_labels_shrink_a_little_before_a_column_is_dropped() {
        let fills_with = |width: f32, n: usize, w: f32, g: f32| (width - (n as f32 * w + (n as f32 - 1.0) * g)).abs() < 0.2;
        let fills = |width: f32, n: usize, w: f32| fills_with(width, n, w, GAP);
        // wide: as many columns as fit at the normal size, the tiles share the width
        let (n, w, size) = layout(474.0, 11, background);
        assert_eq!((n, size), (7, 10.5));
        assert!(fills(474.0, n, w), "{w}");
        // narrower: four columns, the labels a little smaller
        let (n, w, size) = layout(236.0, 11, background);
        assert_eq!(n, 4);
        assert!((8.0..10.5).contains(&size) && w >= (background(size) + 2.0 * PAD).ceil(), "{size} {w}");
        // too narrow for four even at the smallest size: three columns
        assert_eq!(layout(160.0, 11, background).0, 3);
        // a very wide panel: one row, still the whole width
        let (n, w, _) = layout(1600.0, 11, background);
        assert!(n == 11 && fills(1600.0, n, w), "{n} {w}");
        // never a negative width
        let (n, w, _) = layout(40.0, 11, background);
        assert_eq!(n, 3);
        assert!(w >= TILE_MIN);
        assert_eq!(layout(f32::NAN, 11, background).0, 3);
        // icons only: all 11 on one row from narrow (250 pt sidebar -> ~224 pt) through wide, spanning edge-to-edge
        let mut prev_w = 0.0_f32;
        for width in [224.0, 244.0, 354.0, 494.0] {
            let (ic, iw, ig) = icons(width, 11);
            assert_eq!(ic, 11, "{width}: expected 1 row of 11, got {ic}");
            assert!(fills_with(width, ic, iw, ig), "{width}: {ic} × {iw} (gap {ig})");
            assert!(iw >= ICON_MIN && iw >= prev_w, "{width}: {iw} < {prev_w}");
            prev_w = iw;
        }
        // default sidebar (~244 pt content) holds ~20 pt square tiles in one row
        assert!(icons(244.0, 11).1 >= ICON_TARGET - 0.1);
        // wraps to a second row only when one row would drop below ICON_MIN
        let (ic, iw, ig) = icons(180.0, 11);
        assert!(ic < 11 && iw >= ICON_TARGET && fills_with(180.0, ic, iw, ig), "{ic} × {iw} (gap {ig})");
        assert!(icons(f32::NAN, 11).1 >= ICON_MIN);
    }
}
