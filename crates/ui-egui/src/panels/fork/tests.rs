//! Tests of the fork's own code in the parent module.

use std::time::Duration;

use super::*;

// A toast is drawn once and left alone until it starts to fade, then redrawn every 30 ms
// (it redrew every 30 ms for its whole 1.4 s)
#[test]
fn a_toast_sleeps_until_its_fade_starts() {
    assert_eq!(toast_wake(1.4), Duration::from_secs_f64(1.4 - TOAST_FADE_SECONDS));
    assert_eq!(toast_wake(0.25 + 0.5), Duration::from_secs_f64(0.5));
    assert_eq!(toast_wake(0.2), Duration::from_millis(30), "fading");
    assert_eq!(toast_wake(0.0), Duration::from_millis(30));
    assert_eq!(toast_wake(f64::NAN), Duration::from_millis(30), "a clock that is not a number never panics");
}
