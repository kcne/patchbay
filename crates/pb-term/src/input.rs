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

const ESC: u8 = 0x1b;

/// The bytes a key sends under the terminal's modes; None when it sends nothing.
///
/// Legacy keys follow xterm. With a kitty keyboard flag set (`CSI > flags u`) they follow
/// the kitty keyboard protocol: flag 1 disambiguates escape codes, 2 reports repeat and
/// release, 4 reports the shifted key, 8 reports every key as an escape code.
/// ⌘ is left to the app: a legacy terminal has no way to send it.
pub(crate) fn encode_key(key: &Key, mode: TermMode) -> Option<Vec<u8>> {
    if mode.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL) {
        encode_kitty(key, mode)
    } else {
        encode_legacy(key, mode)
    }
}

/// xterm's encoding: no release events, no ⌘.
fn encode_legacy(key: &Key, mode: TermMode) -> Option<Vec<u8>> {
    let mods = key.modifiers;
    if key.kind == KeyKind::Release || mods.logo {
        return None;
    }
    let param = modifier_param(mods);

    if let Some(form) = named_form(key.code) {
        return Some(named_sequence(form, param, None, mode));
    }
    let bytes = match key.code {
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Tab if mods.shift => return Some(with_alt(mods, b"\x1b[Z".to_vec())),
        KeyCode::Tab => vec![b'\t'],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Escape => vec![ESC],
        // Ctrl+1, Ctrl+. and the like have no C0 byte: xterm sends the character itself.
        KeyCode::Char(c) if mods.ctrl => match control_byte(c) {
            Some(byte) => vec![byte],
            None => key
                .text
                .clone()
                .unwrap_or_else(|| c.to_string())
                .into_bytes(),
        },
        KeyCode::Char(c) if mods.alt => {
            // Option composes another character ("∫" for b); Alt sends the key itself.
            alt_char(c, key.text.as_deref(), mods.shift)
                .to_string()
                .into_bytes()
        }
        KeyCode::Char(c) => key
            .text
            .clone()
            .unwrap_or_else(|| c.to_string())
            .into_bytes(),
        _ => return None,
    };
    Some(with_alt(mods, bytes))
}

/// An Alt-modified key is its bytes behind an ESC.
fn with_alt(mods: Mods, mut bytes: Vec<u8>) -> Vec<u8> {
    if mods.alt {
        bytes.insert(0, ESC);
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

/// 1 plus a bit per held modifier, as both encodings write them.
fn modifier_param(mods: Mods) -> u8 {
    1 + u8::from(mods.shift)
        + 2 * u8::from(mods.alt)
        + 4 * u8::from(mods.ctrl)
        + 8 * u8::from(mods.logo)
}

/// How a key with no text and its own sequence is written.
#[derive(Clone, Copy)]
enum Named {
    /// `CSI 1 ; mods X`, or `SS3 X` / `CSI X` with no modifiers (arrows, Home, End).
    Cursor(u8),
    /// `SS3 X` with no modifiers (F1 to F4).
    Ss3(u8),
    /// `CSI n ; mods ~` (Insert, Delete, PageUp, PageDown, F5 to F12).
    Tilde(u8),
}

fn named_form(code: KeyCode) -> Option<Named> {
    Some(match code {
        KeyCode::Up => Named::Cursor(b'A'),
        KeyCode::Down => Named::Cursor(b'B'),
        KeyCode::Right => Named::Cursor(b'C'),
        KeyCode::Left => Named::Cursor(b'D'),
        KeyCode::Home => Named::Cursor(b'H'),
        KeyCode::End => Named::Cursor(b'F'),
        KeyCode::Insert => Named::Tilde(2),
        KeyCode::Delete => Named::Tilde(3),
        KeyCode::PageUp => Named::Tilde(5),
        KeyCode::PageDown => Named::Tilde(6),
        KeyCode::F(n @ 1..=4) => Named::Ss3(b'O' + n),
        KeyCode::F(5) => Named::Tilde(15),
        KeyCode::F(6) => Named::Tilde(17),
        KeyCode::F(7) => Named::Tilde(18),
        KeyCode::F(8) => Named::Tilde(19),
        KeyCode::F(9) => Named::Tilde(20),
        KeyCode::F(10) => Named::Tilde(21),
        KeyCode::F(11) => Named::Tilde(23),
        KeyCode::F(12) => Named::Tilde(24),
        _ => return None,
    })
}

/// The sequence for a named key. `event` is the kitty event type (2 repeat, 3 release),
/// which the modifier field carries after a colon.
fn named_sequence(form: Named, param: u8, event: Option<u8>, mode: TermMode) -> Vec<u8> {
    let suffix = match (param, event) {
        (1, None) => String::new(),
        (param, None) => format!(";{param}"),
        (param, Some(event)) => format!(";{param}:{event}"),
    };
    let plain = suffix.is_empty();
    let text = match form {
        Named::Cursor(letter) if plain && mode.contains(TermMode::APP_CURSOR) => {
            format!("\x1bO{}", letter as char)
        }
        Named::Cursor(letter) if plain => format!("\x1b[{}", letter as char),
        Named::Cursor(letter) => format!("\x1b[1{suffix}{}", letter as char),
        Named::Ss3(letter) if plain => format!("\x1bO{}", letter as char),
        Named::Ss3(letter) => format!("\x1b[1{suffix}{}", letter as char),
        Named::Tilde(number) => format!("\x1b[{number}{suffix}~"),
    };
    text.into_bytes()
}

/// The kitty keyboard protocol, for the flags the program pushed.
fn encode_kitty(key: &Key, mode: TermMode) -> Option<Vec<u8>> {
    let mods = key.modifiers;
    let all_keys = mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC);
    let types = mode.contains(TermMode::REPORT_EVENT_TYPES);
    let event = match key.kind {
        KeyKind::Press => None,
        _ if !types => None,
        KeyKind::Repeat => Some(2),
        KeyKind::Release => Some(3),
    };
    if key.kind == KeyKind::Release && !types {
        return None;
    }
    let param = modifier_param(mods);

    if let Some(form) = named_form(key.code) {
        return Some(named_sequence(form, param, event, mode));
    }

    let code: u32 = match key.code {
        KeyCode::Enter => 13,
        KeyCode::Tab => 9,
        KeyCode::Backspace => 127,
        KeyCode::Escape => 27,
        KeyCode::Char(c) => c.to_lowercase().next().unwrap_or(c) as u32,
        _ => return None,
    };
    let text_key = matches!(key.code, KeyCode::Char(_));
    let has_mods = param > 1;

    // A key that still sends its legacy bytes: Enter, Tab and Backspace with no modifier,
    // and text with at most Shift. Their releases are reported only for "all keys".
    let legacy =
        !all_keys && key.code != KeyCode::Escape && (!has_mods || (text_key && only_shift(mods)));
    if legacy {
        if key.kind == KeyKind::Release {
            return None;
        }
        return match key.code {
            KeyCode::Char(c) => Some(
                key.text
                    .clone()
                    .unwrap_or_else(|| c.to_string())
                    .into_bytes(),
            ),
            KeyCode::Enter => Some(vec![b'\r']),
            KeyCode::Tab => Some(vec![b'\t']),
            _ => Some(vec![0x7f]),
        };
    }

    let mut text = format!("\x1b[{code}");
    if mode.contains(TermMode::REPORT_ALTERNATE_KEYS)
        && mods.shift
        && let Some(shifted) = shifted_key(key, code)
    {
        text.push_str(&format!(":{shifted}"));
    }
    match (param, event) {
        (1, None) => {}
        (param, None) => text.push_str(&format!(";{param}")),
        (param, Some(event)) => text.push_str(&format!(";{param}:{event}")),
    }
    text.push('u');
    Some(text.into_bytes())
}

fn only_shift(mods: Mods) -> bool {
    !mods.alt && !mods.ctrl && !mods.logo
}

/// The code point the key types under Shift, when it is not the key's own.
fn shifted_key(key: &Key, code: u32) -> Option<u32> {
    let KeyCode::Char(c) = key.code else {
        return None;
    };
    let typed = key
        .text
        .as_deref()
        .and_then(|text| (text.chars().count() == 1).then(|| text.chars().next()))
        .flatten()
        .or_else(|| c.to_uppercase().next())?;
    (typed as u32 != code).then_some(typed as u32)
}

/// Whether the key is plain typed text, which the input method should deliver (it composes
/// dead keys and CJK) rather than the key encoder. Under "report all keys as escape codes"
/// every key is an escape code, so none is.
pub(crate) fn is_typed_text(key: &Key, mode: TermMode) -> bool {
    let mods = key.modifiers;
    matches!(key.code, KeyCode::Char(_))
        && key.text.is_some()
        && !(mods.ctrl || mods.alt || mods.logo)
        && !mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC)
}

/// The bytes a mouse event sends under the terminal's modes; None when it sends nothing.
pub(crate) fn encode_mouse(event: MouseReport, mode: TermMode) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    let wheel = matches!(event.button, MouseButton::WheelUp | MouseButton::WheelDown);
    let reported = match event.action {
        MouseAction::Press => true,
        MouseAction::Release => !wheel,
        MouseAction::Drag => mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION),
        MouseAction::Move => mode.contains(TermMode::MOUSE_MOTION),
    };
    if !reported {
        return None;
    }
    let sgr = mode.contains(TermMode::SGR_MOUSE);
    let release = event.action == MouseAction::Release;

    let mut button: u16 = match event.button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::Motionless => 3,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
    };
    // X10 has no way to say which button came up.
    if release && !sgr {
        button = 3;
    }
    if matches!(event.action, MouseAction::Drag | MouseAction::Move) {
        button += 32;
    }
    button += 4 * u16::from(event.modifiers.shift)
        + 8 * u16::from(event.modifiers.alt)
        + 16 * u16::from(event.modifiers.ctrl);

    let column = u32::from(event.column) + 1;
    let row = u32::from(event.row) + 1;
    if sgr {
        let end = if release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{button};{column};{row}{end}").into_bytes());
    }
    // One byte per value, offset by 32: the largest cell is 223.
    let byte = |value: u32| u8::try_from(32 + value).ok();
    Some(vec![
        ESC,
        b'[',
        b'M',
        byte(u32::from(button))?,
        byte(column)?,
        byte(row)?,
    ])
}
