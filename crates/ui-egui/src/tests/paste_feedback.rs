//! Every paste entry point says what happened: a refused paste why, a completed one that it is done. AI mask parts are
//! pasted too, also where no model can find them again (fork, `fork/adaptive-masks.md`).

use std::{sync::Arc, time::Duration};

use lightcraft_catalog::PhotoId;
use lightcraft_develop::{DevelopSettings, Mask, MaskComponent, MaskOp, MaskShape, SegMask};
use lightcraft_engine::Session;
use serde_json::{Value, json};

use crate::{LightcraftApp, Services, headless::Headless, state::Dialog};

const WAIT: Duration = Duration::from_secs(60);

struct Fixture {
    h: Headless,
    ids: [PhotoId; 2],
    before: [Arc<DevelopSettings>; 2],
    commits: u64,
}

impl Fixture {
    fn new() -> Self {
        let mut s = Session::with_demo();
        let ids = s.visible_cloned();
        let source = ids[0];
        let targets = [ids[1], ids[2]];
        s.execute("library.select", &json!({"ids": [source.0]})).unwrap();
        let mut d = DevelopSettings::default();
        d.light.exposure = 0.7;
        d.masks.push(Mask {
            name: "Cached source sky".into(),
            on_photo: true,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Prompt { text: "sky".into(), seg: Some(SegMask::from_logits(1, &[8.0])), detail: vec![], edge: 0.0, region: None },
            }],
            ..Default::default()
        });
        s.set_develop(source, d, "Source").unwrap();
        s.execute("develop.copy", &json!({"groups": ["light", "masks"]})).unwrap();
        s.execute("library.select", &json!({"ids": [targets[0].0, targets[1].0], "active": targets[0].0})).unwrap();
        // No weights and no download: no model here can find the part on another photo.
        s.segmenter.dir = None;
        assert!(s.segmenter.require_model().is_err());
        let before = targets.map(|id| s.develop_of(id).unwrap());
        let commits = s.commits();
        let app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1800.0, 1200.0], 1.0);
        assert!(h.settle(WAIT));
        Self { h, ids: targets, before, commits }
    }

    fn unchanged(&self) {
        for (i, id) in self.ids.into_iter().enumerate() {
            assert_eq!(self.h.app.session.develop_of(id).unwrap(), self.before[i]);
        }
        assert_eq!(self.h.app.session.commits(), self.commits);
        assert!(self.h.app.session.activity.list().is_empty());
    }

    /// The refusal `why` is what the toast says, not success.
    fn says(&self, why: &str) {
        assert!(!why.is_empty() && !why.contains("Settings pasted"), "{why}");
        assert_eq!(self.h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some(why), "show the actual refusal, not success or an invisible status");
    }

    /// Every selected photo got the copied settings in one undo step and the toast says so. The AI part, which no model
    /// here can find, selects nothing (never what was found on the source photo), and the ring says so for each photo.
    fn pasted(&mut self) {
        assert_eq!(self.h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Settings pasted"));
        assert!(self.h.step_until(WAIT, |h| !h.app.session.adaptive_busy()), "the search for the AI parts ends");
        for id in self.ids {
            let d = self.h.app.session.develop_of(id).unwrap();
            assert_eq!(d.light.exposure, 0.7);
            let found: Vec<_> = d.masks.iter().flat_map(|m| &m.components).map(|c| c.shape.seg()).collect();
            assert_eq!(found, [Some(&SegMask::nothing())], "not the source photo's selection");
            assert!(!d.masks.iter().any(Mask::is_waiting), "looked for, and done with");
        }
        let ring = self.h.app.session.activity.finished();
        let row = ring.iter().find(|b| b.kind == "adaptiveMasks").expect("the search in the ring");
        assert_eq!((row.failed, row.reported), (2, false), "both photos are named as not found: {row:?}");
        self.h.app.session.undo_step().unwrap();
        for (i, id) in self.ids.into_iter().enumerate() {
            assert_eq!(self.h.app.session.develop_of(id).unwrap(), self.before[i], "one undo step for the whole selection");
        }
    }
}

fn request(h: &mut Headless, method: &str, params: Value) {
    let r = h.request(method, params, WAIT);
    assert_eq!(r["ok"], true, "{method}: {r}");
}

fn open_dialog(h: &mut Headless) {
    h.app.run("dialog.pasteSettings", json!({})).unwrap();
    assert!(h.settle(WAIT));
}

#[test]
fn the_bottom_bar_pastes_ai_masks_without_a_model() {
    let mut f = Fixture::new();
    request(&mut f.h, "ui.clickWidget", json!({"id": "button:copySettings"}));
    f.pasted();
}

#[test]
fn both_paste_commands_report_immediate_errors() {
    for command in ["develop.paste", "develop.pastePrevious"] {
        let mut f = Fixture::new();
        // nothing copied, and no photo before this one
        f.h.app.session.clipboard = None;
        f.h.app.session.previous_active = None;
        let why = f.h.app.run(command, json!({})).unwrap_err();
        f.unchanged();
        f.says(&why);
    }
}

#[test]
fn selected_settings_refusal_keeps_choices_and_allows_a_retry() {
    let mut f = Fixture::new();
    open_dialog(&mut f.h);
    request(&mut f.h, "ui.clickWidget", json!({"id": "pasteGroup:masks"}));
    let copied = f.h.app.session.clipboard.take();
    request(&mut f.h, "ui.clickWidget", json!({"id": "button:dialogOk"}));
    f.unchanged();
    let said = f.h.app.ui.toast.take().expect("the refusal is said").0;
    assert_eq!(f.h.app.run("develop.paste", json!({})).unwrap_err(), said, "the command's own reason");
    f.says(&said);
    assert!(matches!(&f.h.app.ui.dialog, Some(Dialog::PasteSettings { groups }) if groups == &["light"]));
    // The same choices paste once there is something to paste, without opening a new dialog.
    f.h.app.session.clipboard = copied;
    request(&mut f.h, "ui.clickWidget", json!({"id": "button:dialogOk"}));
    assert!(f.h.app.ui.dialog.is_none());
    assert_eq!(f.h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Settings pasted"));
    for id in f.ids {
        let d = f.h.app.session.develop_of(id).unwrap();
        assert_eq!((d.light.exposure, d.masks.len()), (0.7, 0), "only what was chosen");
    }
    assert_eq!(f.h.app.session.commits(), f.commits + 1);
    f.h.app.session.undo_step().unwrap();
    for (i, id) in f.ids.into_iter().enumerate() {
        assert_eq!(f.h.app.session.develop_of(id).unwrap(), f.before[i]);
    }
}

#[test]
fn control_confirmation_keeps_refused_paste_choices_too() {
    let mut f = Fixture::new();
    open_dialog(&mut f.h);
    f.h.app.session.clipboard = None;
    let r = f.h.request("ui.dialog.confirm", json!({}), WAIT);
    assert_eq!(r["ok"], false, "{r}");
    f.unchanged();
    f.says(r["error"].as_str().unwrap());
    assert!(matches!(&f.h.app.ui.dialog, Some(Dialog::PasteSettings { groups }) if groups == &["light", "masks"]));
}

#[test]
fn successful_synchronous_batch_pastes_announce_completion_from_both_commands() {
    for command in ["develop.paste", "develop.pastePrevious"] {
        let mut f = Fixture::new();
        let r = f.h.app.run(command, json!({"groups": ["light"]})).unwrap();
        assert_eq!(r["changed"], 2);
        assert_eq!(f.h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Settings pasted"));
        assert!(f.h.app.session.activity.list().is_empty());
    }
}

fn click_painted(h: &mut Headless, label: &str) {
    let p = h
        .view
        .painted_shapes()
        .into_iter()
        .find_map(|shape| match shape {
            egui::epaint::Shape::Text(text) if text.galley.job.text == label && text.pos.y < h.size.y - 80.0 => {
                Some(text.pos + text.galley.size() * 0.5)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("{label} not painted: {:?}", h.painted_text()));
    request(h, "ui.click", json!({"x": p.x, "y": p.y}));
}

#[test]
fn both_context_menu_paste_actions_paste_ai_masks_on_the_whole_selection() {
    for selected_settings in [false, true] {
        let mut f = Fixture::new();
        f.h.app.ui.view = crate::state::ViewMode::PhotoGrid;
        assert!(f.h.settle(WAIT));
        request(&mut f.h, "ui.clickWidget", json!({"id": format!("thumb:{}", f.ids[0].0), "button": "right"}));
        f.h.step();
        if selected_settings {
            click_painted(&mut f.h, "Paste Selected Settings…");
            assert!(f.h.settle(WAIT));
            request(&mut f.h, "ui.clickWidget", json!({"id": "button:dialogOk"}));
            assert!(f.h.app.ui.dialog.is_none(), "a paste that worked closes the dialog");
        } else {
            click_painted(&mut f.h, "Paste Edit Settings");
        }
        f.pasted();
        assert_eq!(f.h.app.session.selection.ids, f.ids);
    }
}
