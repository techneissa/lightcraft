//! Forehead mask derived from MediaPipe's 478 face landmarks: the facial skin above the eyebrows and below the
//! hairline (the hair part), feathered softly at its edges.

use crate::types::{Landmark, NormRect, Part, Person, Plane};

// MediaPipe 478 face mesh landmark indices (subject's right is "r", left "l").
const EYE_OUTER_R: usize = 33;
const EYE_OUTER_L: usize = 263;
const CHIN: usize = 152;
/// Upper edge of the eyebrows, from the subject's right temple to the left.
pub const BROWS: [usize; 10] = [70, 63, 105, 66, 107, 336, 296, 334, 293, 300];
/// Top of the face's outline (hairline contour), right to left.
pub const OUTLINE_TOP: [usize; 11] = [21, 54, 103, 67, 109, 10, 338, 297, 332, 284, 251];

/// How far above the brows the forehead polygon starts, as a fraction of face height.
const BROW_GAP: f32 = 0.025;
/// How far above the top of the face mesh the polygon reaches (so high hairlines are cut by Facial Skin and Hair).
const FOREHEAD_UP: f32 = 0.16;
/// Half-width of the soft edge around the forehead polygon, as a fraction of face height.
const FEATHER: f32 = 0.025;
/// Largest side of a fallback forehead plane built from a person's existing planes.
const MAX_FALLBACK_SIDE: usize = 256;

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Distance from a point to a closed polygon's outline, positive inside, negative outside.
fn signed_inside(poly: &[(f32, f32)], x: f32, y: f32) -> f32 {
    let n = poly.len();
    if n < 3 {
        return -1.0;
    }
    let mut inside = false;
    let mut best = f32::MAX;
    for i in 0..n {
        let (Some(&(ax, ay)), Some(&(bx, by))) = (poly.get(i), poly.get((i + 1) % n)) else { continue };
        if (ay > y) != (by > y) && x < (bx - ax) * (y - ay) / (by - ay) + ax {
            inside = !inside;
        }
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = dx * dx + dy * dy;
        let t = if len2 > 0.0 { (((x - ax) * dx + (y - ay) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
        let d = ((x - ax - t * dx).powi(2) + (y - ay - t * dy).powi(2)).sqrt();
        best = best.min(d);
    }
    if inside { best } else { -best }
}

/// The forehead polygon and feather radius in photo pixels, from MediaPipe landmarks (`iw × ih` photo size).
fn polygon(landmarks: &[Landmark], iw: f32, ih: f32) -> Option<(Vec<(f32, f32)>, f32)> {
    let pt = |i: usize| -> Option<(f32, f32)> {
        let l = landmarks.get(i)?;
        (l.x.is_finite() && l.y.is_finite()).then_some((l.x * iw, l.y * ih))
    };
    let (er, el) = (pt(EYE_OUTER_R)?, pt(EYE_OUTER_L)?);
    let chin = pt(CHIN)?;
    let mid = ((er.0 + el.0) * 0.5, (er.1 + el.1) * 0.5);
    let (dx, dy) = (chin.0 - mid.0, chin.1 - mid.1);
    let half_face = (dx * dx + dy * dy).sqrt();
    if !half_face.is_finite() || half_face < 1e-3 {
        return None;
    }
    let up = (-dx / half_face, -dy / half_face);
    let eye_span = ((el.0 - er.0).powi(2) + (el.1 - er.1).powi(2)).sqrt();
    let face_size = (half_face * 2.0).max(eye_span * 1.5);
    let shift = |p: (f32, f32), k: f32| (p.0 + up.0 * k * face_size, p.1 + up.1 * k * face_size);

    let mut poly = Vec::with_capacity(BROWS.len() + OUTLINE_TOP.len());
    for &i in &BROWS {
        poly.push(shift(pt(i)?, BROW_GAP));
    }
    for &i in OUTLINE_TOP.iter().rev() {
        poly.push(shift(pt(i)?, FOREHEAD_UP));
    }
    let feather = (FEATHER * face_size).max(1.0);
    Some((poly, feather))
}

/// Whether `person` has the landmarks and facial skin needed to compute a forehead mask.
pub fn can_compute(person: &Person) -> bool {
    person.parts.contains_key(&Part::FacialSkin) && polygon(&person.landmarks, 1000.0, 1000.0).is_some()
}

/// Forehead values on a face grid (`photo` pixel coordinates per cell, parallel to `skin`, `hair`, `brows`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn from_face_grid(
    landmarks: &[Landmark],
    iw: f32,
    ih: f32,
    photo: &[(f32, f32)],
    skin: &[f32],
    hair: &[f32],
    brows: &[f32],
) -> Option<Vec<f32>> {
    let (poly, feather) = polygon(landmarks, iw, ih)?;
    let out: Vec<f32> = photo
        .iter()
        .enumerate()
        .map(|(i, &(px, py))| {
            let s = skin.get(i).copied().unwrap_or(0.0);
            if s <= 0.0 {
                return 0.0;
            }
            let h = hair.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
            let b = brows.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
            let w = smoothstep(-feather, feather, signed_inside(&poly, px, py));
            (w * s * (1.0 - h) * (1.0 - b)).clamp(0.0, 1.0)
        })
        .collect();
    out.iter().any(|&v| v > 0.05).then_some(out)
}

/// Compute a forehead [`Plane`] directly from `person`'s landmarks and existing part planes (`FacialSkin`, `Hair`,
/// `Eyebrows`). Used as a fallback when a parse carries landmarks without a pre-stored [`Part::Forehead`] plane.
pub fn for_person(person: &Person, width: usize, height: usize) -> Option<Plane> {
    let (iw, ih) = (width.max(1) as f32, height.max(1) as f32);
    let (poly, feather) = polygon(&person.landmarks, iw, ih)?;
    let skin_planes = person.parts.get(&Part::FacialSkin)?;
    if skin_planes.is_empty() {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for &(px, py) in &poly {
        x0 = x0.min(px - feather);
        y0 = y0.min(py - feather);
        x1 = x1.max(px + feather);
        y1 = y1.max(py + feather);
    }
    let rect = NormRect::new(x0 / iw, y0 / ih, x1 / iw, y1 / ih).clamped()?;
    // match the facial skin plane's density (capped)
    let cell_x = skin_planes.iter().filter(|p| p.is_valid()).map(|p| p.rect.width() / p.width as f32).fold(f32::INFINITY, f32::min);
    let cell_y = skin_planes.iter().filter(|p| p.is_valid()).map(|p| p.rect.height() / p.height as f32).fold(f32::INFINITY, f32::min);
    let pw = if cell_x.is_finite() && cell_x > 0.0 { ((rect.width() / cell_x).ceil() as usize).clamp(16, MAX_FALLBACK_SIDE) } else { 64 };
    let ph = if cell_y.is_finite() && cell_y > 0.0 { ((rect.height() / cell_y).ceil() as usize).clamp(16, MAX_FALLBACK_SIDE) } else { 64 };
    let mut data = vec![0.0f32; pw * ph];
    let mut peak = 0.0f32;
    for y in 0..ph {
        let ny = rect.y0 + (y as f32 + 0.5) / ph as f32 * rect.height();
        let py = ny * ih;
        for x in 0..pw {
            let nx = rect.x0 + (x as f32 + 0.5) / pw as f32 * rect.width();
            let px = nx * iw;
            let s = person.sample(Part::FacialSkin, nx, ny);
            if s <= 0.0 {
                continue;
            }
            let h = person.sample(Part::Hair, nx, ny).clamp(0.0, 1.0);
            let b = person.sample(Part::Eyebrows, nx, ny).clamp(0.0, 1.0);
            let w = smoothstep(-feather, feather, signed_inside(&poly, px, py));
            let v = (w * s * (1.0 - h) * (1.0 - b)).clamp(0.0, 1.0);
            if let Some(d) = data.get_mut(y * pw + x) {
                *d = v;
            }
            peak = peak.max(v);
        }
    }
    (peak >= 0.05).then_some(Plane { rect, width: pw, height: ph, data, split: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a synthetic 478-point frontal face in normalized `[0, 1]` coordinates:
    /// hairline at `y = 0.25`, brows at `y = 0.45`, eyes at `y = 0.52`, chin at `y = 0.80`, face x in `0.25..0.75`.
    pub(crate) fn synthetic_landmarks() -> Vec<Landmark> {
        let mut lm = vec![Landmark { x: 0.5, y: 0.5, z: 0.0 }; 478];
        lm[EYE_OUTER_R] = Landmark { x: 0.34, y: 0.52, z: 0.0 };
        lm[EYE_OUTER_L] = Landmark { x: 0.66, y: 0.52, z: 0.0 };
        lm[CHIN] = Landmark { x: 0.50, y: 0.80, z: 0.0 };
        for (k, &idx) in BROWS.iter().enumerate() {
            let t = k as f32 / (BROWS.len() - 1) as f32;
            lm[idx] = Landmark { x: 0.30 + t * 0.40, y: 0.45, z: 0.0 };
        }
        for (k, &idx) in OUTLINE_TOP.iter().enumerate() {
            let t = k as f32 / (OUTLINE_TOP.len() - 1) as f32;
            lm[idx] = Landmark { x: 0.26 + t * 0.48, y: 0.25, z: 0.0 };
        }
        lm
    }

    fn band_plane(y0: f32, y1: f32) -> Plane {
        let (w, h) = (100, 100);
        let mut data = vec![0.0; w * h];
        for y in 0..h {
            let ny = (y as f32 + 0.5) / h as f32;
            if ny >= y0 && ny <= y1 {
                for x in 25..75 {
                    data[y * w + x] = 1.0;
                }
            }
        }
        Plane { rect: NormRect::new(0.0, 0.0, 1.0, 1.0), width: w, height: h, data, split: false }
    }

    #[test]
    fn forehead_lies_between_brows_and_hairline_without_covering_brows_or_hair() {
        let mut person = Person { face: Some(NormRect::new(0.25, 0.25, 0.75, 0.80)), landmarks: synthetic_landmarks(), ..Person::default() };
        // Hair above y = 0.28, FacialSkin from y = 0.28 to 0.80, Eyebrows on y = 0.44..0.48
        person.parts.insert(Part::Hair, vec![band_plane(0.05, 0.28)]);
        person.parts.insert(Part::FacialSkin, vec![band_plane(0.28, 0.80)]);
        person.parts.insert(Part::Eyebrows, vec![band_plane(0.44, 0.48)]);

        let plane = for_person(&person, 400, 400).expect("synthetic face yields a forehead plane");

        // Mid-forehead (between hairline y=0.28 and brows y=0.45) is strongly selected
        assert!(plane.sample(0.50, 0.35) > 0.9, "mid-forehead: {}", plane.sample(0.50, 0.35));
        // Hair rows (above hairline y=0.28) are excluded
        for y in [0.10, 0.20, 0.26] {
            assert!(plane.sample(0.50, y) < 0.01, "hair row y={y} must not be covered: {}", plane.sample(0.50, y));
        }
        // Eyebrow rows (y=0.44..0.48) and below (eyes, cheeks, chin) are excluded
        for y in [0.45, 0.47, 0.55, 0.70] {
            assert!(plane.sample(0.50, y) < 0.01, "brow/lower face row y={y} must not be covered: {}", plane.sample(0.50, y));
        }
        // Feathered edge: there is a smooth transition row just above the eyebrows (strictly between 0 and 1)
        let samples: Vec<f32> = (0..40).map(|i| plane.sample(0.50, 0.40 + i as f32 * 0.0015)).collect();
        assert!(samples.iter().any(|&v| v > 0.05 && v < 0.95), "expected feathered transition above brows, got {samples:?}");
    }

    #[test]
    fn missing_or_degenerate_landmarks_return_none() {
        let mut person = Person::default();
        person.parts.insert(Part::FacialSkin, vec![band_plane(0.2, 0.8)]);
        assert!(for_person(&person, 400, 400).is_none());
        // All landmarks collapsed to one point
        person.landmarks = vec![Landmark { x: 0.5, y: 0.5, z: 0.0 }; 478];
        assert!(for_person(&person, 400, 400).is_none());
    }
}
