//! Help ▸ Keyboard Shortcuts (⌘/): the window is [`crate::keybinds::window`] (two shortcuts per
//! command, chords, the Assign Shortcut box); this module keeps its old path for the dialog frame.

pub use crate::keybinds::window::body;
#[cfg(test)]
pub(crate) use crate::keybinds::window::fixed_rows;
