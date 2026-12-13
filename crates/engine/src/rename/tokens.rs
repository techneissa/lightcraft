//! The file-name tokens for catalog photos: [`craft_naming`]'s template engine, fed from a
//! [`Photo`]. `{date}` is the capture time, else the import time ([`Photo::date`]); `{folder}` is the
//! name of the folder a file source is in (nothing for a demo photo).

use craft_naming::NameInput;
pub(crate) use craft_naming::replace_reserved;
pub(super) use craft_naming::split_ext;
pub use craft_naming::{DATE_DIRECTIVES, TOKENS, TokenHelp, folder_template_error, token_example, token_summary, unknown_tokens};

use super::{Path, Photo, PhotoId, Source};

/// The template input for `p`.
pub fn name_input(p: &Photo) -> NameInput {
    let mut input = NameInput::new(p.file_name.clone());
    input.folder = match &p.source {
        Source::File { path } => Path::new(path).parent().and_then(Path::file_name).map(|f| f.to_string_lossy().to_string()).unwrap_or_default(),
        Source::Demo { .. } => String::new(),
    };
    input.date = p.date().to_string();
    input.camera = p.meta.effective_camera().to_string();
    input.lens = p.meta.effective_lens().to_string();
    input.iso = p.meta.effective_iso();
    input.rating = p.rating;
    input.title = p.meta.title.clone();
    input.creator = p.meta.creator.clone();
    input
}

/// Why `name` can't be a file or folder name as typed: the first character a name can't hold (`/ \ : * ? " < > |`
/// or a control character), named; `None` when it has none. Rename Photos and Rename Folder refuse such a name
/// instead of quietly writing `-` for it ([`expand`] still does that for what a token brings in).
pub fn name_char_problem(name: &str) -> Option<String> {
    let c = name.chars().find(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control())?;
    Some(if c.is_control() { "a name can't contain a control character".to_string() } else { format!("a name can't contain “{c}”") })
}

/// Why `template` can't be used to rename photos: it is empty, or its own text (outside the `{…}` tokens) has a
/// character a file name can't hold ([`name_char_problem`]).
pub fn rename_template_error(template: &str) -> Option<String> {
    if template.trim().is_empty() {
        return Some("the template is empty".into());
    }
    let mut literal = String::new();
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        literal.push_str(&rest[..i]);
        match rest[i..].find('}') {
            Some(j) => rest = &rest[i + j + 1..],
            None => {
                literal.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    literal.push_str(rest);
    name_char_problem(&literal).map(|why| format!("the template: {why}"))
}

/// How templates behave, one sentence each (shown under the token list).
pub const TEMPLATE_NOTES: &[&str] = &[
    "The original extension is always added; {ext} only puts it inside the name as well.",
    "A blank template keeps the original names.",
    "{date} is the capture time; a photo without one uses the time it was imported.",
    "Missing metadata ({camera}, {title}…) leaves an empty gap; a name that comes out empty keeps the original name.",
    "Unknown tags stay as typed — check the preview for a {typo}.",
    "Characters not allowed in file names (/ \\ : * ? \" < > |) become -; an existing name gets -1, -2….",
];

/// A fixed photo the help's examples are computed from (`IMG_0042.CR3`, 14 Jan 2026 05:58:48).
pub fn sample_photo() -> Photo {
    let mut p =
        Photo::new(PhotoId(0), Source::File { path: "/Card/DCIM/IMG_0042.CR3".into() }, "IMG_0042.CR3", "CR3", 6000, 4000, "2026-01-20T10:00:00");
    p.captured = Some("2026-01-14T05:58:48".into());
    p.rating = 4;
    p.meta.camera = "Canon EOS R5".into();
    p.meta.lens = "RF24-70mm F2.8".into();
    p.meta.iso = Some(400);
    p.meta.title = "Harbour".into();
    p.meta.creator = "Ann Lee".into();
    p
}

/// The folders (relative to the destination) a folder template gives `p` ([`craft_naming::expand_folder`]):
/// each level's tokens expanded and made a safe folder name; a level that comes out empty is `unknown`.
/// Check [`folder_template_error`] first.
pub fn expand_folder(template: &str, p: &Photo, seq: usize) -> Vec<String> {
    craft_naming::expand_folder(template, &name_input(p), seq)
}

/// Every token with its meaning and example, the date directives and the notes, as JSON (the
/// `photo.renameTokens` command).
pub fn token_help_json() -> serde_json::Value {
    let tokens: Vec<serde_json::Value> = TOKENS
        .iter()
        .map(|t| serde_json::json!({"tag": t.tag, "aliases": t.aliases, "meaning": t.meaning, "example": token_example(t.tag)}))
        .collect();
    let directives: Vec<serde_json::Value> = DATE_DIRECTIVES.iter().map(|(d, m)| serde_json::json!({"directive": d, "meaning": m})).collect();
    serde_json::json!({
        "tokens": tokens,
        "dateDirectives": directives,
        "notes": TEMPLATE_NOTES,
        "sample": "IMG_0042.CR3, captured 2026-01-14 05:58:48",
    })
}

/// Expand `template` for `p` (sequence number `seq`) into a file name with `p`'s extension.
pub fn expand(template: &str, p: &Photo, seq: usize) -> String {
    craft_naming::expand(template, &name_input(p), seq)
}

/// The template's tokens replaced for `p` (no extension added, nothing sanitized). A bare `{seq}`
/// is zero-padded to `seq_width` digits.
pub fn expand_tokens(template: &str, p: &Photo, seq: usize, seq_width: usize) -> String {
    craft_naming::expand_tokens(template, &name_input(p), seq, seq_width)
}

/// [`expand_tokens`] with more tokens: `extra(name, arg, tag)` (the name lower-cased, the text
/// after `:`, the whole tag without braces) answers a token first; `None` leaves it to the rename
/// tokens (and an unknown one stays as typed). Slideshow text overlays add their tokens this way.
pub fn expand_tokens_with(
    template: &str,
    p: &Photo,
    seq: usize,
    seq_width: usize,
    extra: &dyn Fn(&str, Option<&str>, &str) -> Option<String>,
) -> String {
    craft_naming::expand_tokens_with(template, &name_input(p), seq, seq_width, extra)
}
