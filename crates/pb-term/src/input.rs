//! What a key or a mouse event sends to the program, under the modes it set.
//! Pure: no GPUI, no I/O.

use alacritty_terminal::term::TermMode;

/// A key, named by what it is, not by what it types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyCode {
    /// A character key, as the unshifted key produces it (`a`, `1`, `[`, space).
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    /// F1 to F12.
    F(u8),
}

/// The modifier keys held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    /// Alt, which is Option on a Mac.
    pub alt: bool,
    pub ctrl: bool,
    /// ⌘.
    pub logo: bool,
}

/// Whether the key went down, repeats, or came up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyKind {
    #[default]
    Press,
    Repeat,
    Release,
}

/// One key event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub code: KeyCode,
    /// What the key types with these modifiers, when it types anything.
    pub text: Option<String>,
    pub modifiers: Mods,
    pub kind: KeyKind,
}

/// A mouse button, or a wheel direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    /// Motion with no button down.
    Motionless,
    WheelUp,
    WheelDown,
}

/// What the pointer did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MouseAction {
    Press,
    Release,
    /// Moved with a button down.
    Drag,
    /// Moved with no button down.
    Move,
}

/// A mouse event on a cell of the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseReport {
    pub button: MouseButton,
    pub action: MouseAction,
    /// 0 is the left column.
    pub column: u16,
    /// 0 is the top row of the view.
    pub row: u16,
    pub modifiers: Mods,
}

/// The bytes a key sends under the terminal's modes; None when it sends nothing.
pub(crate) fn encode_key(_key: &Key, _mode: TermMode) -> Option<Vec<u8>> {
    todo!("legacy and kitty key encoding")
}

/// The bytes a mouse event sends under the terminal's modes; None when it sends nothing.
pub(crate) fn encode_mouse(_event: MouseReport, _mode: TermMode) -> Option<Vec<u8>> {
    todo!("mouse report encoding")
}
