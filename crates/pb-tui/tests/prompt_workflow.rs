//! The one-prompt workflow other surfaces start bare briefs with.

#[test]
fn prompt_workflow_is_the_built_in_prompt_toml() {
    let workflow = pb_tui::prompt_workflow();

    assert_eq!(workflow.path, "built-in/prompt.toml");
    assert_eq!(workflow.text, include_str!("../src/prompt.toml"));
}
