//! The command palette: every key the screen acts on, as words to search.

use crate::keys::{KeyRow, screen_keys};
use crate::view::{Key, View};

/// One command: what it does, the key it runs as, and that key as shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Command {
    pub(crate) does: String,
    pub(crate) keys: String,
    pub(crate) key: Key,
}

/// The commands of the screen under the palette whose words hold every
/// word of `query`, those starting as typed first, then those with a word
/// that does, each in the footer's order. Keys that only move are left
/// out; a question's choices come one by one.
pub(crate) fn commands(view: &View, query: &str) -> Vec<Command> {
    let mut found: Vec<Command> = Vec::new();
    for row in screen_keys(view) {
        if row.keys == "1-9" {
            let choices = view.picked_ask().map(|ask| ask.choices.clone());
            for (n, choice) in choices.unwrap_or_default().iter().take(9).enumerate() {
                let digit = char::from(b'1' + n as u8);
                found.push(Command {
                    does: format!("choose {choice}"),
                    keys: digit.to_string(),
                    key: Key::Char(digit),
                });
            }
        } else if let Some(key) = key_of(&row) {
            found.push(Command {
                does: row.does.to_string(),
                keys: row.keys.to_string(),
                key,
            });
        }
    }
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    found.retain(|command| {
        let does = command.does.to_lowercase();
        words.iter().all(|word| does.contains(word.as_str()))
    });
    // A command starting as typed comes first, then one with a word that
    // does: `p` finds pause, then copy the workdir path, then output tab.
    if let Some(first) = words.first() {
        found.sort_by_key(|command| {
            let does = command.does.to_lowercase();
            if does.starts_with(first.as_str()) {
                0
            } else if does
                .split_whitespace()
                .any(|word| word.starts_with(first.as_str()))
            {
                1
            } else {
                2
            }
        });
    }
    found
}

/// The one key a row runs as; `None` for moving and ranges.
fn key_of(row: &KeyRow) -> Option<Key> {
    match row.keys {
        "Enter" => Some(Key::Enter),
        "Tab" => Some(Key::Tab),
        "Esc" => Some(Key::Esc),
        "[ ]" => Some(Key::Char(']')),
        keys => {
            let mut chars = keys.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Some(Key::Char(c)),
                _ => None,
            }
        }
    }
}
