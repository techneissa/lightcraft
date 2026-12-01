//! Fork (issue #355): brush, gradient and radial parts that move with their mask's AI part.
//!
//! A mask that combines an AI part with hand-made parts (Person plus a brush that adds hair) means the hand-made parts
//! relative to what the AI part found. When the mask goes to another photo (Paste, Sync, a preset) its AI part is found
//! there again ([`super`]); its brush, linear and radial parts are then moved from the box the AI part selected on the
//! first photo ([`Mask::ai_box`]) to the box it selects on the new one: the same place inside the box, scaled with it.
//! The mask's first AI part is the one they follow. A part that can't follow (where the AI part was on the first photo is
//! not known, or nothing was found on the new one) stays where it was in the frame.

use std::sync::Arc;

use lightcraft_geom::Point;

use crate::{Mask, MaskShape, SegMask};

/// The box a selection selects (its cells above one half), normalized `[x0, y0, x1, y1]` in the mask's coordinates;
/// `None` when it selects nothing, waits to be found, or is damaged.
pub fn selected_box(seg: &SegMask) -> Option<[f64; 4]> {
    if seg.is_waiting() {
        return None;
    }
    let side = seg.side as usize;
    let logits = seg.logits()?;
    let r = seg.bounds()?;
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for (i, _) in logits.iter().enumerate().filter(|(_, l)| **l > 0.0) {
        let (x, y) = (i % side, i / side);
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
    }
    if x0 == usize::MAX {
        return None;
    }
    let (n, w, h) = (side as f64, r[2] - r[0], r[3] - r[1]);
    Some([r[0] + x0 as f64 / n * w, r[1] + y0 as f64 / n * h, r[0] + (x1 + 1) as f64 / n * w, r[1] + (y1 + 1) as f64 / n * h])
}

/// Whether a part is drawn by hand at a place in the frame: a brush, a linear or a radial gradient.
fn hand_made(shape: &MaskShape) -> bool {
    matches!(shape, MaskShape::Brush { .. } | MaskShape::Linear { .. } | MaskShape::Radial { .. })
}

/// The part the hand-made parts follow: the mask's first AI part.
fn anchor(m: &Mask) -> Option<&MaskShape> {
    m.components.iter().map(|c| &c.shape).find(|s| s.is_detected())
}

/// Whether this mask has hand-made parts that follow an AI part.
pub fn follows(m: &Mask) -> bool {
    anchor(m).is_some() && m.components.iter().any(|c| hand_made(&c.shape))
}

/// The box the mask's AI part selects on its photo, found there (not waiting).
pub fn found_box(m: &Mask) -> Option<[f64; 4]> {
    anchor(m)?.seg().and_then(selected_box)
}

/// Where the mask's AI part was on the photo the mask comes from: the box kept with it, else the one its selection
/// shows.
pub fn source_box(m: &Mask) -> Option<[f64; 4]> {
    m.ai_box.or_else(|| found_box(m))
}

/// Whether the mask's AI part waits to be found on its photo.
pub fn anchor_waiting(m: &Mask) -> bool {
    anchor(m).is_some_and(MaskShape::is_waiting)
}

/// Before the mask's AI parts are marked waiting on another photo: keep where its AI part was, for the hand-made parts
/// to follow it there. Whether they can (`false`: the mask has some but where the AI part was is not known).
pub fn keep_box(m: &mut Mask) -> bool {
    if !follows(m) {
        return true;
    }
    m.ai_box = source_box(m);
    m.ai_box.is_some()
}

/// Move the mask's hand-made parts from its AI part's box `from` to its box `to`; the kept box is dropped. Whether
/// they moved (`false`: a box is empty or not a box, and the parts stay where they were).
pub fn place(m: &mut Mask, from: [f64; 4], to: [f64; 4]) -> bool {
    m.ai_box = None;
    let (fw, fh, tw, th) = (from[2] - from[0], from[3] - from[1], to[2] - to[0], to[3] - to[1]);
    if ![fw, fh, tw, th].iter().all(|v| v.is_finite() && *v > 0.0) || !from.iter().chain(&to).all(|v| v.is_finite()) {
        return false;
    }
    let (sx, sy) = (tw / fw, th / fh);
    // (sizes and radii are fractions of the long edge, one number for both directions)
    let scale = (sx * sy).sqrt();
    let at = |p: Point| Point { x: to[0] + (p.x - from[0]) * sx, y: to[1] + (p.y - from[1]) * sy };
    for c in &mut m.components {
        match &mut c.shape {
            MaskShape::Brush { strokes } => {
                for s in strokes {
                    s.points = s.points.iter().copied().map(at).collect::<Arc<[Point]>>();
                    s.size *= scale;
                }
            }
            MaskShape::Linear { start, end } => (*start, *end) = (at(*start), at(*end)),
            MaskShape::Radial { center, rx, ry, .. } => {
                *center = at(*center);
                (*rx, *ry) = (*rx * scale, *ry * scale);
            }
            _ => {}
        }
    }
    true
}

/// Once the mask's AI part is found on its photo, move its hand-made parts there from the box kept with it. Whether
/// some could not move (nothing found there, or no box kept although it has hand-made parts). A mask with no box kept
/// and none to move is left alone (also one whose parts are found again on their own photo).
pub fn follow_found(m: &mut Mask) -> bool {
    let Some(from) = m.ai_box else { return false };
    // (the AI part still waits: moved when it is found)
    if anchor_waiting(m) {
        return false;
    }
    if !follows(m) {
        m.ai_box = None;
        return false;
    }
    match found_box(m) {
        Some(to) => !place(m, from, to),
        None => {
            m.ai_box = None;
            true
        }
    }
}

/// How many of `after`'s masks that `before` doesn't have (a preset added them) have hand-made parts that can't follow
/// their AI part: where it was is not known.
pub fn unplaced_new(before: &crate::DevelopSettings, after: &crate::DevelopSettings) -> usize {
    after.masks.iter().filter(|m| !before.masks.iter().any(|b| b.id == m.id) && follows(m) && m.ai_box.is_none()).count()
}
