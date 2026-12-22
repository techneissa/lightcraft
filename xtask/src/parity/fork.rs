//! The fork's own tracker rows (`fork/parity-checklist.md`), read over official's: a row with an id official also has
//! replaces official's, any other row joins its section. Official's document stays as official has it, so the summary
//! of both together is in the fork's file.

use super::{BTreeSet, Doc, HashSet, Path, check, check_headless, parse};

pub const DOC: &str = "fork/parity-checklist.md";

/// The fork's document: its text and its rows.
pub fn read(root: &Path) -> Result<(String, Doc), String> {
    let md = std::fs::read_to_string(root.join(DOC)).map_err(|e| format!("{DOC}: {e}"))?;
    let doc = parse(&md);
    Ok((md, doc))
}

/// Drop the official rows the fork has its own version of, with their references: they may cite code the fork left out.
pub fn drop_replaced(official: &mut Doc, own: &Doc) {
    let ids: HashSet<&str> = own.rows.iter().map(|r| r.id.as_str()).collect();
    let replaced: HashSet<usize> = official.rows.iter().filter(|r| ids.contains(r.id.as_str())).map(|r| r.line).collect();
    official.rows.retain(|r| !replaced.contains(&r.line));
    official.refs.retain(|(line, _)| !replaced.contains(line));
}

/// The problems of the fork's rows, named by the fork's file.
pub fn problems(
    own: &Doc,
    commands: &BTreeSet<String>,
    controls: &BTreeSet<String>,
    engine: &BTreeSet<String>,
    ui: &BTreeSet<String>,
    file_lines: impl Fn(&str) -> Option<usize>,
) -> Vec<String> {
    let mut found = check(own, commands, controls, file_lines);
    found.extend(check_headless(own, engine, ui));
    found.into_iter().map(|p| p.replacen(super::DOC, DOC, 1)).collect()
}

/// Both documents' rows, each of the fork's at the end of its section, for the summary.
pub fn joined(mut official: Doc, own: Doc) -> Doc {
    for row in own.rows {
        let at = official.rows.iter().rposition(|r| r.section == row.section).map_or(official.rows.len(), |i| i + 1);
        official.rows.insert(at, row);
    }
    official.refs.extend(own.refs);
    official
}
