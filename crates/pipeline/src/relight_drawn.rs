//! Fork (issues #351 and #376, `fork/relight.md`): the render planes a drag's next step takes again. A drag of one light
//! leaves the water, Distance Fade, the rays and the other lights' beams as they were, yet every step brought each of
//! them to the render's size again, and the device took them up again. They are kept here by the plane they are drawn
//! from, the field and the frame; the same [`MaskAlpha`] back is also how the device knows it already has one.

use std::any::Any;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use lightcraft_raster::Plane;
use lightcraft_relight::Field;

use crate::masks::MaskAlpha;

/// A field plane at a render's pixels, as shares of its strongest value `top` (the strength the finish stage applies).
pub(crate) struct Drawn {
    pub alpha: Arc<MaskAlpha>,
    pub top: f32,
}

/// The frames whose planes are kept: any view's, not an export's.
const KEEP_PIXELS: usize = 5 << 20;
/// The most bytes of planes kept: the water's eight planes of the largest frame kept, and a little more.
const KEEP_BYTES: usize = 192 << 20;

struct Entry {
    /// The source plane's address, which of its sets, the field's address and the frame ([`crate::Plan::geo`]).
    key: (usize, u8, usize, u64),
    /// Holds both addresses of the key, so neither is given to another plane while this is kept.
    source: Weak<dyn Any + Send + Sync>,
    _field: Weak<Field>,
    planes: Arc<Vec<Option<Drawn>>>,
    bytes: usize,
}

static KEPT: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

pub(crate) fn forget() {
    KEPT.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// Set `which` of the planes drawn from `source` on `field` for the `w × h` frame keyed `geo`: the kept one, else what
/// `make` draws (each plane's shares and its strongest value; `None` for a plane with nothing in it), kept.
pub(crate) fn drawn<S: Any + Send + Sync>(
    (source, which): (&Arc<S>, u8),
    field: &Arc<Field>,
    (geo, w, h): (u64, usize, usize),
    make: impl FnOnce() -> Vec<Option<(Vec<f32>, f32)>>,
) -> Arc<Vec<Option<Drawn>>> {
    let key = (Arc::as_ptr(source) as usize, which, Arc::as_ptr(field) as usize, geo);
    {
        let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = kept.iter().position(|e| e.key == key) {
            let entry = kept.remove(at);
            let planes = entry.planes.clone();
            kept.insert(0, entry);
            return planes;
        }
    }
    let planes: Arc<Vec<Option<Drawn>>> = Arc::new(
        make()
            .into_iter()
            .map(|p| p.map(|(data, top)| Drawn { alpha: Arc::new(MaskAlpha::from_plane(Plane { width: w, height: h, data })), top }))
            .collect(),
    );
    let bytes: usize = planes
        .iter()
        .flatten()
        .map(|d| {
            let [x0, y0, x1, y1] = d.alpha.bounds();
            x1.saturating_sub(x0) * y1.saturating_sub(y0) * 4
        })
        .sum();
    if w.saturating_mul(h) <= KEEP_PIXELS {
        let weak = Arc::downgrade(source);
        let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
        // (a source let go is drawn from no more)
        kept.retain(|e| e.key != key && e.source.strong_count() > 0);
        kept.insert(0, Entry { key, source: weak, _field: Arc::downgrade(field), planes: planes.clone(), bytes });
        let mut total = 0;
        kept.retain(|e| {
            total += e.bytes;
            total <= KEEP_BYTES
        });
    }
    planes
}
