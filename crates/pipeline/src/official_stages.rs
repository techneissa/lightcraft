//! Official LightCraft's measured stages that the fork leaves off, in one place (techneissa, 2026-12-22,
//! `fork/merge-lanes.md`, "Decided for this merge").
//!
//! Official's process 18 also runs a colour mixer, Colour Grading and Highlights fitted to Camera Raw
//! ([`crate::mixer_stage`], [`crate::grading_stage`], [`crate::hs_range`]) and a default base curve for a raw whose
//! camera profile has none ([`crate::default_tone`]). In the fork a photo saved at 18 renders as it did before that
//! merge; Color Mixer, Color Grading and Highlights stay the fork's on every process, and the default base curve applies
//! from process 19 on. Each stage asks here whether it runs; the GPU kernel reads what they decide from
//! [`crate::finish::FinishParams`], so CPU and GPU follow the same line, and taking a stage later is a change to it.

use lightcraft_develop::{DevelopSettings, Process};

/// The first process official's colour mixer stage runs on ([`crate::mixer_stage`]); `None`: none, the fork's mixer
/// (`ColorOps::mixer`) applies on every process.
pub const MIXER_STAGE_FROM: Option<Process> = None;
/// The first process official's Colour Grading stage runs on ([`crate::grading_stage`]); `None`: none, the fork's
/// grading (`ColorOps::grading`) applies on every process.
pub const GRADING_STAGE_FROM: Option<Process> = None;
/// The first process on which Highlights acts relative to the frame's tonal range ([`crate::hs_range`]); `None`:
/// none, the fork's Highlights (`finish::shadows_highlights_delta`) applies on every process.
pub const HS_RANGE_FROM: Option<Process> = None;
/// The first process on which a raw whose profile has no tone curve gets the fitted default base curve
/// ([`crate::default_tone`]).
pub const DEFAULT_TONE_FROM: Option<Process> = Some(Process::V19);

fn from(first: Option<Process>, s: &DevelopSettings) -> bool {
    first.is_some_and(|p| s.process.process() >= p)
}

/// Whether official's colour mixer stage replaces the colour tools' mixer for `s`.
pub fn mixer_stage(s: &DevelopSettings) -> bool {
    from(MIXER_STAGE_FROM, s)
}

/// Whether official's Colour Grading stage replaces the colour tools' grading for `s`.
pub fn grading_stage(s: &DevelopSettings) -> bool {
    from(GRADING_STAGE_FROM, s)
}

/// Whether Highlights acts relative to the frame's tonal range for `s`.
pub fn hs_range(s: &DevelopSettings) -> bool {
    from(HS_RANGE_FROM, s)
}

/// Whether a raw without a profile tone curve takes the fitted default base curve for `s`.
pub fn default_tone(s: &DevelopSettings) -> bool {
    from(DEFAULT_TONE_FROM, s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_develop::Wheel;

    /// A photo saved at process 18 with Color Mixer, Color Grading and Highlights set renders as before the merge:
    /// none of official's measured stages is chosen for it, nor for the latest process, and the colour tools keep
    /// the fork's mixer and grading. The default base curve starts at 19.
    #[test]
    fn process_18_and_the_latest_keep_the_forks_mixer_grading_and_highlights() {
        for process in [Process::V18, Process::LATEST] {
            let mut s = DevelopSettings { process: process.version(), ..Default::default() };
            s.mixer.orange.sat = 30.0;
            s.mixer.blue.hue = -20.0;
            s.grading.shadows = Wheel { hue: 210.0, sat: 40.0, lum: 0.0 };
            s.light.highlights = -60.0;
            assert!(crate::mixer_stage::MixerStage::new(&s).is_none(), "{process:?}: official's mixer stage");
            assert!(crate::grading_stage::GradingStage::new(&s).is_none(), "{process:?}: official's grading stage");
            assert!(!crate::hs_range::wanted(&s), "{process:?}: official's Highlights");
            let ops = crate::colorops::ColorOps::new(&s);
            assert!(ops.mixer && ops.grading.is_some() && ops.measured_grading.is_none(), "{process:?}: the fork's colour tools");
        }
        let at = |p: Process| default_tone(&DevelopSettings { process: p.version(), ..Default::default() });
        assert!(!at(Process::V18) && at(Process::V19) && at(Process::LATEST));
    }
}
