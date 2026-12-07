//! A small single-line text field with a cursor.

use bmux_keyboard::{KeyCode, KeyStroke};

/// What a key press did to a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldOutcome {
    /// The text or cursor changed.
    Changed,
    /// The key is not a field key.
    Ignored,
}

/// An editable line of text.
#[derive(Clone, Default)]
pub struct TextField {
    text: String,
    cursor: usize,
    /// Render as bullets.
    pub masked: bool,
    /// Placeholder shown when empty.
    pub placeholder: String,
}

impl std::fmt::Debug for TextField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextField")
            .field("len", &self.text.chars().count())
            .field("masked", &self.masked)
            .finish_non_exhaustive()
    }
}

impl TextField {
    /// An empty field with a placeholder.
    #[must_use]
    pub fn new(placeholder: impl Into<String>) -> Self {
        Self {
            placeholder: placeholder.into(),
            ..Self::default()
        }
    }

    /// A masked field (passwords, secrets).
    #[must_use]
    pub fn secret(placeholder: impl Into<String>) -> Self {
        Self {
            masked: true,
            ..Self::new(placeholder)
        }
    }

    /// Start with a value.
    #[must_use]
    pub fn with_value(mut self, value: &str) -> Self {
        self.set(value);
        self
    }

    /// The current text.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.text
    }

    /// Whether the field is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Cursor position in characters.
    #[must_use]
    pub const fn cursor(&self) -> usize {
        self.cursor
    }

    /// Replace the text (cursor to end).
    pub fn set(&mut self, value: &str) {
        value.clone_into(&mut self.text);
        self.cursor = value.chars().count();
    }

    /// Clear the text.
    pub fn clear(&mut self) {
        self.set("");
    }

    /// Take the text, clearing the field.
    pub fn take(&mut self) -> String {
        let value = self.text.clone();
        self.clear();
        value
    }

    /// Insert text at the cursor (paste).
    pub fn insert_str(&mut self, s: &str) {
        for c in s.chars().filter(|c| !c.is_control()) {
            self.insert(c);
        }
    }

    fn byte_index(&self, chars: usize) -> usize {
        self.text
            .char_indices()
            .nth(chars)
            .map_or(self.text.len(), |(i, _)| i)
    }

    fn insert(&mut self, c: char) {
        let at = self.byte_index(self.cursor);
        self.text.insert(at, c);
        self.cursor += 1;
    }

    /// The text as displayed (bullets when masked).
    #[must_use]
    pub fn display(&self) -> String {
        if self.masked {
            "•".repeat(self.text.chars().count())
        } else {
            self.text.clone()
        }
    }

    /// Handle an editing key.
    pub fn handle_key(&mut self, key: KeyStroke) -> FieldOutcome {
        let len = self.text.chars().count();
        let ctrl = key.modifiers.ctrl;
        match key.key {
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = len,
            KeyCode::Char('u') if ctrl => {
                let at = self.byte_index(self.cursor);
                self.text.replace_range(..at, "");
                self.cursor = 0;
            }
            KeyCode::Char('k') if ctrl => {
                let at = self.byte_index(self.cursor);
                self.text.truncate(at);
            }
            KeyCode::Char('w') if ctrl => {
                let chars: Vec<char> = self.text.chars().collect();
                let mut start = self.cursor;
                while start > 0 && chars[start - 1].is_whitespace() {
                    start -= 1;
                }
                while start > 0 && !chars[start - 1].is_whitespace() {
                    start -= 1;
                }
                let (a, b) = (self.byte_index(start), self.byte_index(self.cursor));
                self.text.replace_range(a..b, "");
                self.cursor = start;
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.alt => self.insert(c),
            KeyCode::Space => self.insert(' '),
            KeyCode::Backspace if self.cursor > 0 => {
                let (a, b) = (
                    self.byte_index(self.cursor - 1),
                    self.byte_index(self.cursor),
                );
                self.text.replace_range(a..b, "");
                self.cursor -= 1;
            }
            KeyCode::Delete if self.cursor < len => {
                let (a, b) = (
                    self.byte_index(self.cursor),
                    self.byte_index(self.cursor + 1),
                );
                self.text.replace_range(a..b, "");
            }
            KeyCode::Left if self.cursor > 0 => self.cursor -= 1,
            KeyCode::Right if self.cursor < len => self.cursor += 1,
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = len,
            KeyCode::Backspace | KeyCode::Delete | KeyCode::Left | KeyCode::Right => {}
            _ => return FieldOutcome::Ignored,
        }
        FieldOutcome::Changed
    }
}

#[cfg(test)]
mod tests {
    use bmux_keyboard::Modifiers;

    use super::*;

    fn key(code: KeyCode) -> KeyStroke {
        KeyStroke {
            key: code,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn editing() {
        let mut f = TextField::new("x");
        for c in "helo".chars() {
            f.handle_key(key(KeyCode::Char(c)));
        }
        f.handle_key(key(KeyCode::Left));
        f.handle_key(key(KeyCode::Char('l')));
        assert_eq!(f.value(), "hello");
        f.handle_key(key(KeyCode::Home));
        f.handle_key(key(KeyCode::Delete));
        assert_eq!(f.value(), "ello");
        f.handle_key(key(KeyCode::End));
        f.handle_key(key(KeyCode::Backspace));
        assert_eq!(f.value(), "ell");
        assert_eq!(f.take(), "ell");
        assert!(f.is_empty());
    }

    #[test]
    fn masked_display_and_unicode() {
        let mut f = TextField::secret("secret");
        f.insert_str("pä55");
        assert_eq!(f.display(), "••••");
        f.handle_key(key(KeyCode::Backspace));
        assert_eq!(f.value(), "pä5");
    }
}
