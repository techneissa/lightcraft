//! The fork's own translations, in files of their own so that official's language files stay as official has them
//! (`fork/merging.md`). They are read after official's, and the fork's wins for the same message. The messages with
//! values (`locales/fork/<code>-formats.json`) are read by `build.rs`.

/// The fork's messages for the language `code` as JSON, or None when the fork has none.
pub(super) fn catalog(code: &str) -> Option<&'static str> {
    Some(match code {
        "zh-hans" => include_str!("../../locales/fork/zh-hans.json"),
        "zh-hant" => include_str!("../../locales/fork/zh-hant.json"),
        "ja" => include_str!("../../locales/fork/ja.json"),
        "pt-br" => include_str!("../../locales/fork/pt-br.json"),
        "es" => include_str!("../../locales/fork/es.json"),
        "de" => include_str!("../../locales/fork/de.json"),
        "ru" => include_str!("../../locales/fork/ru.json"),
        "fr" => include_str!("../../locales/fork/fr.json"),
        "uk" => include_str!("../../locales/fork/uk.json"),
        "pl" => include_str!("../../locales/fork/pl.json"),
        "cs" => include_str!("../../locales/fork/cs.json"),
        "it" => include_str!("../../locales/fork/it.json"),
        "ka" => include_str!("../../locales/fork/ka.json"),
        "sv" => include_str!("../../locales/fork/sv.json"),
        "fi" => include_str!("../../locales/fork/fi.json"),
        "id" => include_str!("../../locales/fork/id.json"),
        "vi" => include_str!("../../locales/fork/vi.json"),
        _ => return None,
    })
}
