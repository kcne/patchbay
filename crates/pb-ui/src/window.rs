//! The app window's shape: size, minimum size and a title bar the app draws itself.

use gpui::{
    Bounds, Pixels, SharedString, Size, TitlebarOptions, WindowBounds, WindowOptions, point, px,
};

/// The size the window opens at.
pub const OPEN_SIZE: Size<Pixels> = Size {
    width: px(1440.0),
    height: px(900.0),
};

/// The window can't shrink below this.
pub const MIN_SIZE: Size<Pixels> = Size {
    width: px(960.0),
    height: px(600.0),
};

/// The window's options at `bounds`, titled `title`: transparent title bar, traffic
/// lights where the title bar leaves room for them.
pub fn options(bounds: Bounds<Pixels>, title: &str) -> WindowOptions {
    // Centred vertically in the title bar, inside the room it leaves on the left.
    let inset = px((pb_theme::SIZE_TITLE_BAR - TRAFFIC_LIGHT) / 2.0);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(MIN_SIZE),
        titlebar: Some(TitlebarOptions {
            title: Some(SharedString::from(title.to_owned())),
            appears_transparent: true,
            traffic_light_position: Some(point(inset, inset)),
        }),
        ..Default::default()
    }
}

/// The height of macOS's window buttons.
const TRAFFIC_LIGHT: f32 = 12.0;

#[cfg(test)]
mod tests {
    use gpui::size;

    use super::*;

    fn bounds() -> Bounds<Pixels> {
        Bounds::new(point(px(0.0), px(0.0)), OPEN_SIZE)
    }

    #[test]
    fn the_window_opens_at_1440_by_900_and_stays_at_least_960_by_600() {
        assert_eq!(OPEN_SIZE, size(px(1440.0), px(900.0)));
        let options = options(bounds(), "Patchbay");
        assert_eq!(
            options.window_bounds,
            Some(WindowBounds::Windowed(bounds()))
        );
        assert_eq!(options.window_min_size, Some(size(px(960.0), px(600.0))));
    }

    #[test]
    fn the_title_bar_is_drawn_by_the_app_with_the_traffic_lights_in_its_room() {
        let options = options(bounds(), "Patchbay");
        let titlebar = options.titlebar.unwrap_or_default();
        assert!(titlebar.appears_transparent);
        assert_eq!(titlebar.title.as_deref(), Some("Patchbay"));
        let lights = titlebar.traffic_light_position.unwrap_or_default();
        // The lights sit inside the room the title bar leaves for them.
        assert!(lights.x > px(0.0) && lights.x < px(pb_theme::SIZE_TRAFFIC_LIGHTS) / 2.0);
        assert!(lights.y > px(0.0) && lights.y < px(pb_theme::SIZE_TITLE_BAR));
    }
}
