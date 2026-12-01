//! Box prompts of an Object selection (issue #490): a box drawn around an object selects it, a box that excludes takes
//! the object inside it away, and clicks refine. SAM 3 takes one box per run, so a selection with boxes is several
//! decoder runs on the same encoded photo, joined here ([`runs`], [`combine`]).

use crate::tracker::Click;

/// A box around one object: corners normalized to the image (0..1, `x0 ≤ x1`, `y0 ≤ y1`); `positive`: the object
/// is added, else taken away.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxPrompt {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub positive: bool,
}

impl BoxPrompt {
    /// Whether the box has an inside (finite corners, in order, not a line).
    pub fn valid(&self) -> bool {
        [self.x0, self.y0, self.x1, self.y1].iter().all(|v| v.is_finite()) && self.x0 < self.x1 && self.y0 < self.y1
    }

    fn holds(&self, c: &Click) -> bool {
        (self.x0..=self.x1).contains(&c.x) && (self.y0..=self.y1).contains(&c.y)
    }
}

/// One decoder run of a selection with boxes.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub clicks: Vec<Click>,
    pub bbox: Option<BoxPrompt>,
    /// The run's object is taken away from the others.
    pub subtract: bool,
}

/// The decoder runs of `clicks` and `boxes`: one per box that adds, with the include clicks inside it and every exclude
/// click; one for the include clicks outside every such box (with every exclude click), when there are any; one per box
/// that takes away, the box alone.
pub fn runs(clicks: &[Click], boxes: &[BoxPrompt]) -> Vec<Run> {
    let adds: Vec<&BoxPrompt> = boxes.iter().filter(|b| b.positive).collect();
    let excluded = clicks.iter().filter(|c| !c.positive).copied();
    let mut out: Vec<Run> = adds
        .iter()
        .map(|b| Run {
            clicks: clicks.iter().filter(|c| c.positive && b.holds(c)).copied().chain(excluded.clone()).collect(),
            bbox: Some(**b),
            subtract: false,
        })
        .collect();
    let loose: Vec<Click> = clicks.iter().filter(|c| c.positive && !adds.iter().any(|b| b.holds(c))).copied().collect();
    if !loose.is_empty() {
        out.push(Run { clicks: loose.into_iter().chain(excluded).collect(), bbox: None, subtract: false });
    }
    out.extend(boxes.iter().filter(|b| !b.positive).map(|b| Run { clicks: Vec::new(), bbox: Some(*b), subtract: true }));
    out
}

/// The selection's logits from its runs' (same size): the union of the runs that add (the largest logit), less each
/// run that takes away. `None` when no run adds.
pub fn combine(runs: Vec<(bool, Vec<f32>)>) -> Option<Vec<f32>> {
    let (subtract, add): (Vec<_>, Vec<_>) = runs.into_iter().partition(|(s, _)| *s);
    let mut add = add.into_iter().map(|(_, l)| l);
    let mut out = add.next()?;
    for l in add {
        out.iter_mut().zip(l).for_each(|(o, v)| *o = o.max(v));
    }
    for (_, l) in subtract {
        out.iter_mut().zip(l).for_each(|(o, v)| *o = o.min(-v));
    }
    Some(out)
}
