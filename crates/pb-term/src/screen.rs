//! What [`Terminal`](crate::Terminal) reads out of libghostty-vt: the theme's colours as
//! its defaults, what it asks to be sent, cells as the [`Frame`](crate::Frame) paints
//! them, and positions in the whole grid, history included.

use libghostty_vt::color::{self, Palette as VtPalette};
use libghostty_vt::effect::{
    ConformanceLevel, DeviceAttributes, DeviceType, OnColorScheme, OnDeviceAttributes, OnPtyWrite,
    OnSize, OnXtversion, PrimaryDeviceAttributes, SecondaryDeviceAttributes,
    TertiaryDeviceAttributes,
};
use libghostty_vt::error::Result;
use libghostty_vt::point::{Coordinate, Point};
use libghostty_vt::render::{CellIteration, Colors};
use libghostty_vt::report::{ColorScheme, SizeReportSize};
use libghostty_vt::screen::CellWide;
use libghostty_vt::style::{Style, StyleColor, Underline as VtUnderline};

use crate::frame::{Cell, Rgb, Underline, UnderlineStyle, block_rects};

pub(crate) type Vt = libghostty_vt::Terminal<'static>;

/// A cell anywhere in the grid: the line (0 is the oldest one kept) and the column.
/// Ordered as the text reads.
pub(crate) type At = (u32, u16);

/// The theme's colours as 8-bit ones.
#[derive(Debug, Clone)]
pub(crate) struct Palette {
    ansi: [Rgb; 16],
    foreground: Rgb,
    background: Rgb,
    cursor: Rgb,
    pub(crate) cursor_text: Rgb,
    pub(crate) selection: Rgb,
    pub(crate) selection_text: Rgb,
    pub(crate) link: Rgb,
}

impl Palette {
    pub(crate) fn new(theme: &pb_theme::Terminal) -> Self {
        Self {
            ansi: theme.ansi.map(Rgb::from_hsla),
            foreground: Rgb::from_hsla(theme.foreground),
            background: Rgb::from_hsla(theme.background),
            cursor: Rgb::from_hsla(theme.cursor),
            cursor_text: Rgb::from_hsla(theme.cursor_text),
            selection: Rgb::from_hsla(theme.selection),
            selection_text: Rgb::from_hsla(theme.selection_fg),
            link: Rgb::from_hsla(theme.link),
        }
    }

    pub(crate) fn background(&self) -> Rgb {
        self.background
    }

    pub(crate) fn foreground(&self) -> Rgb {
        self.foreground
    }

    /// Dark when the text is lighter than what it is on.
    pub(crate) fn scheme(&self) -> ColorScheme {
        let light = |Rgb(r, g, b): Rgb| u16::from(r) + u16::from(g) + u16::from(b);
        if light(self.background) < light(self.foreground) {
            ColorScheme::Dark
        } else {
            ColorScheme::Light
        }
    }

    /// Makes these the terminal's default colours; what the program overrode stays.
    pub(crate) fn apply(&self, vt: &mut Vt) -> Result<()> {
        let mut colours = [color::Rgb::default(); 256];
        for (index, colour) in colours.iter_mut().enumerate() {
            *colour = vt_rgb(self.indexed(index));
        }
        vt.set_default_color_palette(Some(VtPalette(colours)))?
            .set_default_fg_color(Some(vt_rgb(self.foreground)))?
            .set_default_bg_color(Some(vt_rgb(self.background)))?
            .set_default_cursor_color(Some(vt_rgb(self.cursor)))?;
        Ok(())
    }

    /// xterm's 256 colours, the first 16 from the theme.
    fn indexed(&self, index: usize) -> Rgb {
        match index {
            0..=15 => self.ansi[index],
            16..=231 => {
                let level = |n: usize| if n == 0 { 0 } else { (55 + 40 * n) as u8 };
                let cube = index - 16;
                Rgb(level(cube / 36), level(cube / 6 % 6), level(cube % 6))
            }
            _ => {
                let grey = (8 + 10 * index.saturating_sub(232)) as u8;
                Rgb(grey, grey, grey)
            }
        }
    }
}

pub(crate) fn rgb(colour: color::Rgb) -> Rgb {
    Rgb(colour.r, colour.g, colour.b)
}

fn vt_rgb(Rgb(r, g, b): Rgb) -> color::Rgb {
    color::Rgb { r, g, b }
}

/// What the program asked for while its bytes were parsed, and what answering needs.
pub(crate) struct Effects {
    /// Replies for the PTY, in the order asked.
    pub(crate) replies: Vec<Vec<u8>>,
    /// Columns, rows, cell width and cell height.
    pub(crate) size: (u16, u16, u16, u16),
    /// Whether the theme is dark.
    pub(crate) scheme: ColorScheme,
}

impl OnPtyWrite for Effects {
    fn on_pty_write<'t>(&mut self, _vt: &'t libghostty_vt::Terminal<'_>, data: &'t [u8]) {
        self.replies.push(data.to_vec());
    }
}

impl OnSize for Effects {
    fn on_size(&mut self, _vt: &libghostty_vt::Terminal<'_>) -> Option<SizeReportSize> {
        let (columns, rows, cell_width, cell_height) = self.size;
        Some(SizeReportSize {
            rows,
            columns,
            cell_width: cell_width.into(),
            cell_height: cell_height.into(),
        })
    }
}

impl OnColorScheme for Effects {
    fn on_color_scheme(&mut self, _vt: &libghostty_vt::Terminal<'_>) -> Option<ColorScheme> {
        Some(self.scheme)
    }
}

impl OnDeviceAttributes for Effects {
    /// A VT102, which every program knows how to talk to. Vim picks how it reads the mouse
    /// from the firmware version, so that stays one high enough for the modern way.
    fn on_device_attributes(
        &mut self,
        _vt: &libghostty_vt::Terminal<'_>,
    ) -> Option<DeviceAttributes> {
        Some(DeviceAttributes {
            primary: PrimaryDeviceAttributes::new(ConformanceLevel::VT102, &[]),
            secondary: SecondaryDeviceAttributes {
                device_type: DeviceType::VT100,
                firmware_version: 2600,
                rom_cartridge: 1,
            },
            tertiary: TertiaryDeviceAttributes::default(),
        })
    }
}

impl OnXtversion for Effects {
    /// Patchbay's own name: a program that reads "ghostty" counts on features not drawn here.
    fn on_xtversion<'t>(&mut self, _vt: &'t libghostty_vt::Terminal<'_>) -> Option<&'t [u8]> {
        Some(concat!("Patchbay ", env!("CARGO_PKG_VERSION")).as_bytes())
    }
}

/// How one row's cells are coloured.
pub(crate) struct Paint<'a> {
    pub(crate) palette: &'a Palette,
    pub(crate) colors: Colors,
}

impl Paint<'_> {
    fn resolve(&self, colour: StyleColor) -> Option<Rgb> {
        match colour {
            StyleColor::None => None,
            StyleColor::Palette(index) => Some(rgb(self.colors.palette[usize::from(index.0)])),
            StyleColor::Rgb(colour) => Some(rgb(colour)),
        }
    }

    /// None for a spacer and for a blank cell with nothing to paint.
    pub(crate) fn cell(
        &self,
        column: u16,
        cell: &CellIteration<'_, '_>,
        link: bool,
        text: &mut String,
    ) -> Result<Option<Cell>> {
        let wide = cell.raw_cell()?.wide()?;
        if matches!(wide, CellWide::SpacerTail | CellWide::SpacerHead) {
            return Ok(None);
        }
        let style: Style = cell.style()?;
        let mut foreground = rgb(cell.fg_color()?.unwrap_or(self.colors.foreground));
        let mut background = cell.bg_color()?.map(rgb);
        if style.inverse {
            let text_colour = foreground;
            foreground = background.unwrap_or_else(|| rgb(self.colors.background));
            background = Some(text_colour);
        }
        let selected = cell.is_selected()?;
        if selected {
            foreground = self.palette.selection_text;
            background = Some(self.palette.selection);
        }
        let underline = if link {
            Some(Underline {
                style: UnderlineStyle::Single,
                color: self.palette.link,
            })
        } else {
            underline_style(style.underline).map(|kind| Underline {
                style: kind,
                color: self.resolve(style.underline_color).unwrap_or(foreground),
            })
        };

        text.clear();
        if !style.invisible && cell.graphemes_len()? > 0 {
            cell.graphemes_utf8(text)?;
        }
        let blocks = text.chars().next().and_then(block_rects);
        if text == " " {
            text.clear();
        }
        if text.is_empty() && background.is_none() && underline.is_none() && !style.strikethrough {
            return Ok(None);
        }
        Ok(Some(Cell {
            column,
            width: if wide == CellWide::Wide { 2 } else { 1 },
            text: text.clone(),
            foreground,
            background,
            bold: style.bold,
            italic: style.italic,
            faint: style.faint,
            strikeout: style.strikethrough,
            underline,
            selected,
            link,
            blocks: blocks.unwrap_or_default(),
        }))
    }
}

fn underline_style(underline: VtUnderline) -> Option<UnderlineStyle> {
    match underline {
        VtUnderline::None => None,
        VtUnderline::Double => Some(UnderlineStyle::Double),
        VtUnderline::Curly => Some(UnderlineStyle::Curly),
        VtUnderline::Dotted => Some(UnderlineStyle::Dotted),
        VtUnderline::Dashed => Some(UnderlineStyle::Dashed),
        _ => Some(UnderlineStyle::Single),
    }
}

pub(crate) fn point((y, x): At) -> Point {
    Point::Screen(Coordinate { x, y })
}

/// Whether the line `y` goes on in the next one.
pub(crate) fn wraps(vt: &Vt, y: u32) -> bool {
    vt.grid_ref(point((y, 0)))
        .and_then(|cell| cell.row()?.is_wrapped())
        .unwrap_or(false)
}

/// The first and last line of the wrapped line `y` is part of.
pub(crate) fn logical_line(vt: &Vt, y: u32, bottom: u32) -> (u32, u32) {
    let (mut first, mut last) = (y, y);
    while first > 0 && wraps(vt, first - 1) {
        first -= 1;
    }
    while last < bottom && wraps(vt, last) {
        last += 1;
    }
    (first, last)
}

/// The character in a cell, a space for a blank one; None for a wide character's spacer.
pub(crate) fn char_at(vt: &Vt, at: At) -> Option<char> {
    let cell = vt.grid_ref(point(at)).and_then(|cell| cell.cell()).ok()?;
    if matches!(
        cell.wide().ok()?,
        CellWide::SpacerTail | CellWide::SpacerHead
    ) {
        return None;
    }
    let c = cell.codepoint().ok().filter(|c| *c != '\0');
    Some(c.unwrap_or(' '))
}

/// The address of the OSC 8 link on a cell.
pub(crate) fn hyperlink_at(vt: &Vt, at: At) -> Option<String> {
    let cell = vt.grid_ref(point(at)).ok()?;
    if !cell.cell().ok()?.has_hyperlink().ok()? {
        return None;
    }
    // Room for every address: libghostty drops a longer OSC while parsing it.
    let mut uri = vec![0; 2048];
    let length = cell.hyperlink_uri(&mut uri).ok()?;
    uri.truncate(length);
    (!uri.is_empty()).then(|| String::from_utf8_lossy(&uri).into_owned())
}
