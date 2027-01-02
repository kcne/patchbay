//! The full gpui-component palette from tokens: every `ThemeColor` field is set
//! here, so no stock colour leaks; a test fails when an upgrade adds one.

use crate::{Terminal, Theme};
use gpui::Hsla;
use gpui_component::theme::ThemeColor;

pub(crate) fn theme_color(t: &Theme, a: &Terminal) -> ThemeColor {
    let mut colors = ThemeColor::default();
    fill(&mut colors, t, a);
    colors
}

/// Which token fills which gpui-component colour. Hover and active states stay
/// flat (same fill) unless the design has a named fill for them.
fn fill(c: &mut ThemeColor, t: &Theme, a: &Terminal) {
    c.accent = t.bg_hover;
    c.accent_foreground = t.text_1;
    c.accordion = t.bg_ground;
    c.background = t.bg_ground;
    c.border = t.line;
    c.button = t.bg_ground;
    c.button_active = t.bg_raised;
    c.button_foreground = t.text_1;
    c.button_hover = t.bg_raised;
    c.button_danger = t.failed;
    c.button_danger_active = t.failed;
    c.button_danger_foreground = t.key_fill_fg;
    c.button_danger_hover = t.failed;
    c.button_info = t.accent;
    c.button_info_active = t.accent;
    c.button_info_foreground = t.key_fill_fg;
    c.button_info_hover = t.accent;
    c.button_primary = t.key_fill_bg;
    c.button_primary_active = t.key_fill_bg;
    c.button_primary_foreground = t.key_fill_fg;
    c.button_primary_hover = t.key_fill_bg;
    c.button_secondary = t.bg_ground;
    c.button_secondary_active = t.bg_raised;
    c.button_secondary_foreground = t.text_1;
    c.button_secondary_hover = t.bg_raised;
    c.button_success = t.ok;
    c.button_success_active = t.ok;
    c.button_success_foreground = t.key_fill_fg;
    c.button_success_hover = t.ok;
    c.button_warning = t.needs_you;
    c.button_warning_active = t.needs_you;
    c.button_warning_foreground = t.key_fill_fg;
    c.button_warning_hover = t.needs_you;
    c.group_box = t.bg_panel;
    c.group_box_foreground = t.text_2;
    c.caret = t.text_1;
    c.chart_1 = t.id_1;
    c.chart_2 = t.id_2;
    c.chart_3 = t.id_3;
    c.chart_4 = t.id_4;
    c.chart_5 = t.id_5;
    c.chart_bullish = t.meter_on;
    c.chart_bearish = t.failed;
    c.chart_grid = t.graph_grid;
    c.danger = t.failed;
    c.danger_active = t.failed;
    c.danger_foreground = t.key_fill_fg;
    c.danger_hover = t.failed;
    c.description_list_label = t.bg_panel;
    c.description_list_label_foreground = t.text_2;
    c.drag_border = t.accent;
    c.drop_target = t.accent_wash;
    c.foreground = t.text_1;
    c.info = t.accent;
    c.info_active = t.accent;
    c.info_foreground = t.key_fill_fg;
    c.info_hover = t.accent;
    c.input = t.line_strong;
    c.link = t.accent;
    c.link_active = t.accent;
    c.link_hover = t.accent;
    c.list = t.bg_panel;
    c.list_active = t.bg_selected;
    c.list_active_border = t.accent;
    c.list_even = t.bg_panel;
    c.list_head = t.bg_panel;
    c.list_hover = t.bg_hover;
    c.list_highlight_foreground = t.accent;
    c.muted = t.bg_raised;
    c.muted_foreground = t.text_3;
    c.popover = t.bg_raised;
    c.popover_foreground = t.text_1;
    c.primary = t.key_fill_bg;
    c.primary_active = t.key_fill_bg;
    c.primary_foreground = t.key_fill_fg;
    c.primary_hover = t.key_fill_bg;
    c.progress_bar = t.meter_on;
    c.ring = t.focus;
    c.scrollbar = Hsla::transparent_black();
    c.scrollbar_thumb = t.line_strong;
    c.scrollbar_thumb_hover = t.text_3;
    c.secondary = t.bg_ground;
    c.secondary_active = t.bg_raised;
    c.secondary_foreground = t.text_1;
    c.secondary_hover = t.bg_raised;
    c.selection = t.selection;
    c.sidebar = t.bg_panel;
    c.sidebar_accent = t.bg_hover;
    c.sidebar_accent_foreground = t.text_1;
    c.sidebar_border = t.line;
    c.sidebar_foreground = t.text_1;
    c.sidebar_primary = t.key_fill_bg;
    c.sidebar_primary_foreground = t.key_fill_fg;
    c.skeleton = t.bg_raised;
    c.slider_bar = t.accent;
    c.slider_thumb = t.text_1;
    c.success = t.ok;
    c.success_foreground = t.key_fill_fg;
    c.success_hover = t.ok;
    c.success_active = t.ok;
    c.switch = t.bg_raised;
    c.switch_thumb = t.text_1;
    c.tab = t.bg_ground;
    c.tab_active = t.bg_ground;
    c.tab_active_foreground = t.text_1;
    c.tab_bar = t.bg_panel;
    c.tab_bar_segmented = t.bg_raised;
    c.tab_foreground = t.text_3;
    c.table = t.bg_ground;
    c.table_active = t.bg_selected;
    c.table_active_border = t.accent;
    c.table_even = t.bg_ground;
    c.table_head = t.bg_panel;
    c.table_head_foreground = t.text_3;
    c.table_foot = t.bg_panel;
    c.table_foot_foreground = t.text_3;
    c.table_hover = t.bg_hover;
    c.table_row_border = t.line;
    c.title_bar = t.bg_panel;
    c.title_bar_border = t.line;
    c.status_bar = t.bg_panel;
    c.status_bar_border = t.line;
    c.warning = t.needs_you;
    c.warning_active = t.needs_you;
    c.warning_hover = t.needs_you;
    c.warning_foreground = t.key_fill_fg;
    c.overlay = t.elevation_float[0].color;
    c.window_border = t.line;
    c.red = a.ansi[1];
    c.red_light = a.ansi[9];
    c.green = a.ansi[2];
    c.green_light = a.ansi[10];
    c.blue = a.ansi[4];
    c.blue_light = a.ansi[12];
    c.yellow = a.ansi[3];
    c.yellow_light = a.ansi[11];
    c.magenta = a.ansi[5];
    c.magenta_light = a.ansi[13];
    c.cyan = a.ansi[6];
    c.cyan_light = a.ansi[14];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_component_colour_comes_from_a_token() -> Result<(), serde_json::Error> {
        // A colour no token has, in every field the library declares.
        let unset = gpui::hsla(0.123, 0.456, 0.789, 0.5);
        let mut fields = serde_json::to_value(ThemeColor::default())?;
        for value in fields
            .as_object_mut()
            .into_iter()
            .flat_map(|map| map.values_mut())
        {
            *value = serde_json::to_value(unset)?;
        }
        let mut colors: ThemeColor = serde_json::from_value(fields)?;

        fill(&mut colors, &Theme::dark(), &Terminal::dark());

        let unset_field = serde_json::to_value(unset)?;
        let left: Vec<String> = serde_json::to_value(colors)?
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, value)| **value == unset_field)
            .map(|(name, _)| name.clone())
            .collect();
        assert_eq!(left, Vec::<String>::new());
        Ok(())
    }
}
