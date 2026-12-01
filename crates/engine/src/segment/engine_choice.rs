//! Fork feature (`fork/coreml.md`, issue #511): which engine SAM 3 tries first (`segment.settings {engine}`,
//! Settings ▸ Performance ▸ AI masks ▸ AI Masks Run On, Photo ▸ AI Tools).
//!
//! Both engines compute on the Mac's graphics chip: SAM 3's Core ML parts run on the GPU, not the Neural Engine
//! (`lightcraft_segment::coreml::DEFAULT_UNITS`). The SAM 3 row of AI Models (`models.runtime`) still wins when it
//! forces one engine.

use crate::Session;
use crate::model_runtime::{Runtime, SAM3};

/// The engine SAM 3 tries first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Engine {
    /// Core ML when its conversion is installed, else the graphics card.
    #[default]
    CoreMl,
    /// candle on the graphics card (Metal on macOS); Core ML when that can't run it.
    GraphicsCard,
}

impl Engine {
    pub const ALL: [Engine; 2] = [Engine::CoreMl, Engine::GraphicsCard];

    pub fn parse(name: &str) -> Option<Engine> {
        Engine::ALL.into_iter().find(|e| e.name() == name)
    }

    /// The name commands and the settings file use.
    pub fn name(self) -> &'static str {
        match self {
            Engine::CoreMl => "coreml",
            Engine::GraphicsCard => "graphicsCard",
        }
    }

    /// The name the user sees.
    pub fn label(self) -> &'static str {
        match self {
            Engine::CoreMl => "Core ML",
            Engine::GraphicsCard => "Graphics Card",
        }
    }

    /// What runs first when the AI Models row says `row` and the user prefers `preferred`.
    fn first(row: Runtime, preferred: Engine) -> Engine {
        match row {
            Runtime::CoreMl => Engine::CoreMl,
            Runtime::Candle => Engine::GraphicsCard,
            Runtime::Automatic => preferred,
        }
    }
}

impl Session {
    /// The engine SAM 3 tries first now.
    pub fn sam3_engine(&self) -> Engine {
        Engine::first(self.model_runtimes.get(SAM3), self.segmenter.engine())
    }

    /// Choose the engine SAM 3 tries first, kept with the AI mask settings. An AI Models row forcing the other engine
    /// goes back to Automatic, so the choice holds. A model loaded for the other engine is let go at the next request.
    pub fn set_sam3_engine(&mut self, engine: Engine) -> Result<(), String> {
        self.segmenter.set_engine(engine)?;
        if Engine::first(self.model_runtimes.get(SAM3), engine) != engine {
            self.model_runtimes.set(SAM3, Runtime::Automatic)?;
        }
        Ok(())
    }

    /// The runtime a SAM 3 job loads with, and whether Core ML takes over when that fails.
    #[cfg(any(feature = "sam", test))]
    pub(crate) fn sam3_job_runtime(&self) -> (Runtime, bool) {
        match (self.model_runtimes.get(SAM3), self.segmenter.engine()) {
            // (candle only, so the graphics card is what runs; without a Core ML conversion there is nothing to fall
            // back on but the CPU)
            (Runtime::Automatic, Engine::GraphicsCard) => (Runtime::Candle, self.segmenter.sam3_coreml_installed()),
            (row, _) => (row, false),
        }
    }
}
