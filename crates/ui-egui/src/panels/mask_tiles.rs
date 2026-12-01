//! The Create New Mask tiles' layout (fork feature, issues #26 and #495). Both the labelled view and the
//! icons-only view fill the side bar's whole content width in as many columns as fit, with tight [`GAP`] spacing
//! and never with one tile alone on the last row. `masking.rs` draws the tiles with it.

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
/// The narrowest icon-only tile.
const ICON_MIN: f32 = 28.0;

/// Even tile width for `n` columns in `width` with [`GAP`] between them, rounded down to 1/64 pt so `n` tiles plus
/// their gaps never exceed `width` by a floating-point rounding step.
fn room(width: f32, n: usize) -> f32 {
    (((width - (n as f32 - 1.0) * GAP) / n as f32) * 64.0).floor() / 64.0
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

/// Columns and tile width of the icons-only view: as many columns as fit at [`ICON_MIN`] with [`GAP`] between tiles
/// (never with one tile alone on the last row), stretched to fill `width`.
pub fn icons(width: f32, count: usize) -> (usize, f32) {
    let count = count.max(1);
    if count == 1 {
        return (1, width.max(ICON_MIN));
    }
    for n in (2..=count).rev() {
        if count % n == 1 {
            continue;
        }
        let w = room(width, n);
        if w >= ICON_MIN {
            return (n, w);
        }
    }
    let n = if count % 2 == 1 { 3.min(count) } else { 2 };
    (n, room(width, n).max(ICON_MIN))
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
            let (ic, _) = icons(width as f32, 11);
            assert!(11 % ic != 1, "icons {width}: {ic}");
        }
    }

    #[test]
    fn the_tiles_fill_the_width_and_labels_shrink_a_little_before_a_column_is_dropped() {
        let fills = |width: f32, n: usize, w: f32| (width - (n as f32 * w + (n as f32 - 1.0) * GAP)).abs() < 0.1;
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
        // icons only: stretches edge-to-edge at narrow, default and wide widths; all 11 on one row when wide enough
        for width in [204.0, 224.0, 474.0] {
            let (ic, iw) = icons(width, 11);
            assert!(fills(width, ic, iw) && iw >= ICON_MIN, "{width}: {ic} × {iw}");
        }
        assert_eq!(icons(474.0, 11).0, 11);
        assert!(icons(204.0, 11).0 < 11);
        assert!(icons(f32::NAN, 11).1 >= ICON_MIN);
    }
}
