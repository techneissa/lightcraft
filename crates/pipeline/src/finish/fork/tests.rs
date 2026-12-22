//! Tests of the fork in `finish.rs`.

use crate::finish::*;

#[test]
fn v15_takes_the_shadows_amount_linearly_again() {
    for v in [-100.0, -52.0, 0.0, 13.0, 100.0] {
        for p in [Process::V15, Process::V18, Process::LATEST] {
            assert_eq!(tone_slider(v, SHADOWS_EASE, p), (v / 100.0) as f32, "{p:?}");
        }
    }
    // (fork: official eases V13 to V17, the fork V13 and V14 alone)
    assert!(tone_slider(100.0, SHADOWS_EASE, Process::V14) < tone_slider(100.0, SHADOWS_EASE, Process::V15));
}
