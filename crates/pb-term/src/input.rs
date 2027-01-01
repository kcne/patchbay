//! What a key or a mouse event sends to the program, under the modes it set.
//! Ghostty's encoders do it, reading the modes from the terminal. No GPUI, no I/O.

use libghostty_vt::error::Result;
use libghostty_vt::terminal::Terminal as Vt;
use libghostty_vt::{key, mouse};

use crate::terminal::GridSize;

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

/// The key and mouse encoders, with the one event of each that they reuse.
pub(crate) struct Encoders {
    keys: key::Encoder<'static>,
    key: key::Event<'static>,
    mouse: mouse::Encoder<'static>,
    event: mouse::Event<'static>,
}

impl Encoders {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            keys: key::Encoder::new()?,
            key: key::Event::new()?,
            mouse: mouse::Encoder::new()?,
            event: mouse::Event::new()?,
        })
    }

    /// The bytes a key sends under the terminal's modes; empty when it sends nothing.
    ///
    /// ⌘ is left to the app unless the program asked for the kitty keyboard protocol: a
    /// legacy terminal has no way to send it.
    pub(crate) fn key(&mut self, key: &Key, terminal: &Vt<'_>) -> Result<Vec<u8>> {
        let mods = key.modifiers;
        let flags = terminal.kitty_keyboard_flags()?;
        if flags.is_empty() {
            if mods.logo || key.kind == KeyKind::Release {
                return Ok(Vec::new());
            }
            // Ghostty sends modified keys that xterm has no bytes for as `CSI 27 ; …`;
            // a program that asked for nothing gets what xterm sends.
            if let Some(bytes) = xterm(key) {
                return Ok(bytes);
            }
        }
        // F1 to F4 alone stay `SS3 P` to `SS3 S`, which every program reads.
        if let KeyCode::F(n @ 1..=4) = key.code
            && mods == Mods::default()
            && key.kind == KeyKind::Press
        {
            return Ok(vec![0x1b, b'O', b'O' + n]);
        }
        // A key that sent plain text says nothing when it comes up, unless every key is
        // reported as an escape code.
        if key.kind == KeyKind::Release
            && matches!(key.code, KeyCode::Char(_))
            && !(mods.alt || mods.ctrl || mods.logo)
            && !flags.contains(key::KittyKeyFlags::REPORT_ALL)
        {
            return Ok(Vec::new());
        }
        let (code, unshifted) = physical_key(key.code);
        let mut held = key::Mods::empty();
        held.set(key::Mods::SHIFT, mods.shift);
        held.set(key::Mods::ALT, mods.alt);
        held.set(key::Mods::CTRL, mods.ctrl);
        held.set(key::Mods::SUPER, mods.logo);
        // Option composes another character ("∫" for b); Alt sends the key itself.
        let text = match (key.code, mods.alt) {
            (KeyCode::Char(c), true) => Some(alt_char(c, key.text.as_deref(), mods.shift).into()),
            (KeyCode::Char(c), false) => Some(key.text.clone().unwrap_or_else(|| c.to_string())),
            _ => None,
        };
        let consumed = if text.is_some() && mods.shift {
            key::Mods::SHIFT
        } else {
            key::Mods::empty()
        };
        self.key
            .set_action(match key.kind {
                KeyKind::Press => key::Action::Press,
                KeyKind::Repeat => key::Action::Repeat,
                KeyKind::Release => key::Action::Release,
            })
            .set_key(code)
            .set_mods(held)
            .set_consumed_mods(consumed)
            .set_unshifted_codepoint(unshifted)
            .set_utf8(text);
        let mut bytes = Vec::new();
        self.keys
            .set_options_from_terminal(terminal)
            .set_macos_option_as_alt(key::OptionAsAlt::True)
            .encode_to_vec(&self.key, &mut bytes)?;
        Ok(bytes)
    }

    /// Whether the terminal's modes send clicks to the program. The modes alone do not say:
    /// turning one off stops every report, even with an older one still on.
    pub(crate) fn sends_mouse(&mut self, terminal: &Vt<'_>) -> bool {
        // Every mode but X10's, which has no wheel or drag, sends a release.
        let release = MouseReport {
            button: MouseButton::Left,
            action: MouseAction::Release,
            column: 0,
            row: 0,
            modifiers: Mods::default(),
        };
        let one_cell = GridSize {
            columns: 1,
            rows: 1,
            cell_width: 1,
            cell_height: 1,
        };
        self.mouse(release, one_cell, terminal)
            .is_ok_and(|bytes| !bytes.is_empty())
    }

    /// The bytes a mouse event sends under the terminal's modes; empty when it sends
    /// nothing. `size` is the grid the event's cell is in.
    pub(crate) fn mouse(
        &mut self,
        report: MouseReport,
        size: GridSize,
        terminal: &Vt<'_>,
    ) -> Result<Vec<u8>> {
        let button = match report.button {
            MouseButton::Left => Some(mouse::Button::Left),
            MouseButton::Middle => Some(mouse::Button::Middle),
            MouseButton::Right => Some(mouse::Button::Right),
            MouseButton::Motionless => None,
            MouseButton::WheelUp => Some(mouse::Button::Four),
            MouseButton::WheelDown => Some(mouse::Button::Five),
        };
        let wheel = matches!(report.button, MouseButton::WheelUp | MouseButton::WheelDown);
        let action = match report.action {
            // A wheel has no release.
            MouseAction::Release if wheel => return Ok(Vec::new()),
            MouseAction::Press => mouse::Action::Press,
            MouseAction::Release => mouse::Action::Release,
            MouseAction::Drag | MouseAction::Move => mouse::Action::Motion,
        };
        let mut held = key::Mods::empty();
        held.set(key::Mods::SHIFT, report.modifiers.shift);
        held.set(key::Mods::ALT, report.modifiers.alt);
        held.set(key::Mods::CTRL, report.modifiers.ctrl);
        // The encoder works in pixels, and a program can ask for them: the middle of the
        // cell. It refuses a cell of no size, which is one not measured yet.
        let cell_width = size.cell_width.max(1);
        let cell_height = size.cell_height.max(1);
        let x = (f32::from(report.column) + 0.5) * f32::from(cell_width);
        let y = (f32::from(report.row) + 0.5) * f32::from(cell_height);
        self.event
            .set_action(action)
            .set_button(button)
            .set_mods(held)
            .set_position(mouse::Position { x, y });
        let mut bytes = Vec::new();
        self.mouse
            .set_options_from_terminal(terminal)
            .set_size(mouse::EncoderSize {
                screen_width: u32::from(size.columns) * u32::from(cell_width),
                screen_height: u32::from(size.rows) * u32::from(cell_height),
                cell_width: cell_width.into(),
                cell_height: cell_height.into(),
                ..Default::default()
            })?
            .set_any_button_pressed(report.button != MouseButton::Motionless)
            .encode_to_vec(&self.event, &mut bytes)?;
        Ok(bytes)
    }
}

/// xterm's bytes for the keys where Ghostty's differ with no protocol asked for: the ones
/// that type a byte, and F3 with a modifier. None: the encoder's answer is right.
fn xterm(key: &Key) -> Option<Vec<u8>> {
    let mods = key.modifiers;
    let typed = |c: char| key.text.clone().unwrap_or_else(|| c.to_string()).into();
    let bytes = match key.code {
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Tab if mods.shift => b"\x1b[Z".to_vec(),
        KeyCode::Tab => vec![b'\t'],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Escape => vec![0x1b],
        // Ctrl+1, Ctrl+. and the like have no C0 byte: xterm sends the character itself.
        KeyCode::Char(c) if mods.ctrl => control_byte(c).map_or_else(|| typed(c), |b| vec![b]),
        // Option composes another character ("∫" for b); Alt sends the key itself.
        KeyCode::Char(c) if mods.alt => alt_char(c, key.text.as_deref(), mods.shift)
            .to_string()
            .into(),
        KeyCode::F(3) if mods != Mods::default() => {
            let param = 1 + u8::from(mods.shift) + 2 * u8::from(mods.alt) + 4 * u8::from(mods.ctrl);
            return Some(format!("\x1b[1;{param}R").into_bytes());
        }
        _ => return None,
    };
    Some(with_alt(mods, bytes))
}

/// An Alt-modified key is its bytes behind an ESC.
fn with_alt(mods: Mods, mut bytes: Vec<u8>) -> Vec<u8> {
    if mods.alt {
        bytes.insert(0, 0x1b);
    }
    bytes
}

/// The key Alt+`c` stands for: the typed character when it is plain ASCII, else the
/// base key, upper-cased under Shift.
fn alt_char(c: char, text: Option<&str>, shift: bool) -> char {
    match text.and_then(|t| t.chars().next()) {
        Some(typed) if typed.is_ascii() && shift => typed,
        _ if shift => c.to_uppercase().next().unwrap_or(c),
        _ => c,
    }
}

/// Ctrl+`c` as a C0 control byte, when there is one.
fn control_byte(c: char) -> Option<u8> {
    let byte = match c.to_ascii_lowercase() {
        c @ 'a'..='z' => c as u8 - b'a' + 1,
        ' ' | '@' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '/' | '7' => 0x1f,
        _ => return None,
    };
    Some(byte)
}

/// Ghostty's name for the key, and the character it types with no modifier.
fn physical_key(code: KeyCode) -> (key::Key, char) {
    use key::Key as K;
    const LETTERS: [K; 26] = [
        K::A,
        K::B,
        K::C,
        K::D,
        K::E,
        K::F,
        K::G,
        K::H,
        K::I,
        K::J,
        K::K,
        K::L,
        K::M,
        K::N,
        K::O,
        K::P,
        K::Q,
        K::R,
        K::S,
        K::T,
        K::U,
        K::V,
        K::W,
        K::X,
        K::Y,
        K::Z,
    ];
    const DIGITS: [K; 10] = [
        K::Digit0,
        K::Digit1,
        K::Digit2,
        K::Digit3,
        K::Digit4,
        K::Digit5,
        K::Digit6,
        K::Digit7,
        K::Digit8,
        K::Digit9,
    ];
    const FUNCTION: [K; 12] = [
        K::F1,
        K::F2,
        K::F3,
        K::F4,
        K::F5,
        K::F6,
        K::F7,
        K::F8,
        K::F9,
        K::F10,
        K::F11,
        K::F12,
    ];
    let named = match code {
        KeyCode::Char(c) => {
            let c = c.to_lowercase().next().unwrap_or(c);
            let key = match c {
                'a'..='z' => LETTERS[usize::from(c as u8 - b'a')],
                '0'..='9' => DIGITS[usize::from(c as u8 - b'0')],
                ' ' => K::Space,
                '`' => K::Backquote,
                '\\' => K::Backslash,
                '[' => K::BracketLeft,
                ']' => K::BracketRight,
                ',' => K::Comma,
                '=' => K::Equal,
                '-' => K::Minus,
                '.' => K::Period,
                '\'' => K::Quote,
                ';' => K::Semicolon,
                '/' => K::Slash,
                _ => K::Unidentified,
            };
            return (key, c);
        }
        KeyCode::Enter => K::Enter,
        KeyCode::Tab => K::Tab,
        KeyCode::Backspace => K::Backspace,
        KeyCode::Escape => K::Escape,
        KeyCode::Up => K::ArrowUp,
        KeyCode::Down => K::ArrowDown,
        KeyCode::Left => K::ArrowLeft,
        KeyCode::Right => K::ArrowRight,
        KeyCode::Home => K::Home,
        KeyCode::End => K::End,
        KeyCode::PageUp => K::PageUp,
        KeyCode::PageDown => K::PageDown,
        KeyCode::Insert => K::Insert,
        KeyCode::Delete => K::Delete,
        KeyCode::F(n) => FUNCTION
            .get(usize::from(n).wrapping_sub(1))
            .copied()
            .unwrap_or(K::Unidentified),
    };
    (named, '\0')
}

/// Whether the key is plain typed text, which the input method should deliver (it composes
/// dead keys and CJK) rather than the key encoder. Under "report all keys as escape codes"
/// every key is an escape code, so none is.
pub(crate) fn is_typed_text(key: &Key, reports_all_keys: bool) -> bool {
    let mods = key.modifiers;
    matches!(key.code, KeyCode::Char(_))
        && key.text.is_some()
        && !(mods.ctrl || mods.alt || mods.logo)
        && !reports_all_keys
}
