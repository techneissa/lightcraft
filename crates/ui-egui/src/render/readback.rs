//! The pixels of the loupe and its zoom window for an eyedropper's magnifier, including a render drawn straight from the
//! GPU (which keeps no CPU copy): read back once per render while the magnifier asks for it.

use std::sync::Arc;

use lightcraft_catalog::PhotoId;
use lightcraft_engine::media::QuickSource;

use super::super::{Renderer, Slot};

/// What a view of the loupe shows of a photo, for the magnifier.
pub struct ViewPixels {
    pub pixels: Arc<egui::ColorImage>,
    pub size: [usize; 2],
    /// The colours are the photo's current look (not a stand-in from another look: the embedded camera JPEG, a
    /// thumbnail-level render), so a value read from them is the edit's.
    pub current: bool,
}

impl Renderer {
    /// The pixels `slot` ([`Slot::Main`] or its zoom window, [`Slot::Region`]) shows of `photo` (`None` when it shows
    /// another photo or nothing readable yet).
    pub fn view_pixels(&mut self, slot: Slot, photo: PhotoId) -> Option<ViewPixels> {
        let t = self.textures.get(&slot).filter(|t| t.photo == photo)?;
        let (size, current) = (t.size, t.quick.is_none_or(|q| q == QuickSource::Cached));
        if let Some(pixels) = t.pixels.clone() {
            return Some(ViewPixels { pixels, size, current });
        }
        t.native?;
        if let Some(pixels) = self.read_back.get(&slot) {
            return Some(ViewPixels { pixels: pixels.clone(), size, current });
        }
        let image = self.screen.as_ref()?.read(self.native_frames.get(&slot)?)?;
        let pixels = Arc::new(image);
        self.read_back.insert(slot, pixels.clone());
        Some(ViewPixels { pixels, size, current })
    }
}
