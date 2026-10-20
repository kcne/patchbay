//! Draws a [`View`]. Pure: the same view gives the same screen.

use ratatui::Frame;

use crate::view::View;

pub(crate) fn render(view: &View, frame: &mut Frame<'_>) {
    todo!("{:?} {:?}", view.patches.len(), frame.area())
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};
    use serde_json::json;

    use super::*;
    use crate::fixtures::*;
    use crate::view::Key;

    fn screen(view: &View) -> String {
        let mut terminal = match Terminal::new(TestBackend::new(80, 24)) {
            Ok(terminal) => terminal,
            Err(error) => panic!("terminal: {error}"),
        };
        if let Err(error) = terminal.draw(|frame| render(view, frame)) {
            panic!("draw: {error}");
        }
        terminal.backend().to_string()
    }

    fn view_with(patches: serde_json::Value, asks: serde_json::Value) -> View {
        let mut view = View::new();
        view.found("1.0.0", "1.0.0");
        view.apply(&event("patches", "patches", patches));
        view.apply(&event("asks", "asks", asks));
        view
    }

    #[test]
    fn patches_list_renders_from_summaries() {
        let mut stuck = patch(2, "beta", "waiting");
        stuck["stuck"] = json!({"error": "the workdir is gone"});
        stuck["open_asks"] = json!(1);
        let view = view_with(
            json!([
                patch(1, "alpha", "running"),
                stuck,
                patch(3, "old", "closed")
            ]),
            json!([]),
        );

        insta::assert_snapshot!(screen(&view));
    }

    #[test]
    fn ask_queue_shows_asks_across_patches() {
        let mut first = ask(1, 1, "next");
        first.why = Some("failed(workdir)".to_string());
        let mut second = ask(2, 2, "question");
        second.text = Some("Which database?".to_string());
        let view = view_with(
            json!([patch(1, "alpha", "needs_you")]),
            json!([first, second]),
        );

        let screen = screen(&view);

        assert!(screen.contains("alpha"), "{screen}");
        assert!(screen.contains("failed(workdir)"), "{screen}");
        assert!(screen.contains("00000000"), "falls back to an id prefix: {screen}");
        assert!(screen.contains("Which database?"), "{screen}");
    }

    #[test]
    fn version_mismatch_shows_the_restart_line() {
        let mut view = view_with(json!([]), json!([]));
        view.found("0.9.0", "1.0.0");

        insta::assert_snapshot!(screen(&view));
    }

    #[test]
    fn a_lost_daemon_shows_the_reconnecting_line() {
        let mut view = view_with(json!([patch(1, "alpha", "running")]), json!([]));
        view.lost();

        let screen = screen(&view);

        assert!(screen.contains("reconnecting"), "{screen}");
        assert!(screen.contains("alpha"), "the last screen stays: {screen}");
    }

    #[test]
    fn picking_an_ask_shows_its_text_and_actions() {
        let mut next = ask(1, 1, "next");
        next.text = Some("The build failed twice.".to_string());
        next.steps = vec![from(json!("fix")), from(json!("lint"))];
        let mut review = ask(2, 1, "review");
        review.text = Some("Please look at the diff.".to_string());
        let mut view = view_with(json!([patch(1, "alpha", "needs_you")]), json!([next, review]));
        view.key(Key::Tab);
        view.key(Key::Enter);
        let first = screen(&view);
        view.key(Key::Esc);
        view.key(Key::Down);
        view.key(Key::Enter);
        let second = screen(&view);

        insta::assert_snapshot!("next_ask", first);
        insta::assert_snapshot!("review_ask", second);
    }

    #[test]
    fn the_help_lists_the_keys() {
        let mut view = view_with(json!([]), json!([]));
        view.key(Key::Char('?'));

        let screen = screen(&view);

        assert!(screen.contains("Tab"), "{screen}");
        assert!(screen.contains("quit"), "{screen}");
    }
}
