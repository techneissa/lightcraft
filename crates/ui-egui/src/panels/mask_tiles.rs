//! The Create New Mask tiles' layout (fork feature, issues #26 and #495). With labels: the tiles share the side bar's
//! whole width, as many columns as fit, never with one tile alone on the last row. Icons only: one row of small
//! buttons. `masking.rs` draws the tiles with it.

/// Space between tiles.
pub const GAP: f32 = 2.0;
/// Room left and right of a tile's label.
pub const PAD: f32 = 2.0;
/// The narrowest tile with labels (its icon and focus ring).
const TILE_MIN: f32 = 24.0;
/// The label sizes tried, largest first: a label shrinks a little before a column is dropped.
const SIZES: [f32; 6] = [10.5, 10.0, 9.5, 9.0, 8.5, 8.0];
/// More columns than this only with labels at the largest size: a wide side bar doesn't shrink them.
const SHRINK_UP_TO: usize = 5;
/// The narrowest and widest icon-only button.
const ICON_MIN: f32 = 18.0;
const ICON_MAX: f32 = 32.0;

/// Columns, tile width and label size of the grid of `count` tiles in `width`, `label(size)` being the widest word of
/// any label at a font size (labels wrap between words). The most columns (one count that would leave a single tile on
/// the last row is skipped) whose tiles hold that word at a size down to 8 pt; the tiles share the whole width. In a
/// panel too narrow even for that, the fewest columns without a lone tile, their words breaking.
pub fn layout(width: f32, count: usize, label: impl Fn(f32) -> f32) -> (usize, f32, f32) {
    let room = |n: usize| (width - (n as f32 - 1.0) * GAP) / n as f32;
    for n in (2..=count).rev() {
        if count % n == 1 {
            continue;
        }
        let sizes = if n > SHRINK_UP_TO { &SIZES[..1] } else { &SIZES[..] };
        for &size in sizes {
            if room(n) >= (label(size) + 2.0 * PAD).ceil().max(TILE_MIN) {
                return (n, room(n), size);
            }
        }
    }
    let n = if count % 2 == 1 { 3 } else { 2 };
    (n, room(n).max(TILE_MIN), SIZES[SIZES.len() - 1])
}

/// Buttons per row and button width of the icons-only view: all `count` in one row, spread over `width` up to 32 pt
/// each; only a width too narrow for that at 18 pt each starts a second row.
pub fn icons(width: f32, count: usize) -> (usize, f32) {
    let per_row = ((width / ICON_MIN).floor() as usize).clamp(1, count.max(1));
    (per_row, (width / per_row as f32).floor().clamp(ICON_MIN, ICON_MAX))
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
        // icons only: one row at the narrowest side bar's content width, a second only below that
        assert_eq!(icons(204.0, 11).0, 11);
        assert!(icons(150.0, 11).0 < 11);
        assert_eq!(icons(f32::NAN, 11).0, 1);
    }
}
