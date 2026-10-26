//! Handoff files (D24): where a run writes its handoff, and which of its
//! `##` sections it filled.

use std::path::{Path, PathBuf};

use crate::{HandoffSha, RunKey};

/// The handoff file as the daemon read it when a run's turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffCheck {
    /// Where the file is.
    pub path: PathBuf,
    /// The hash of `text`, under which the store keeps it.
    pub sha: HandoffSha,
    /// The file's content; the decider reads its sections and never stores it.
    pub text: String,
}

/// A handoff in the log: where the file is and the hash of its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffRef {
    pub path: PathBuf,
    pub sha: HandoffSha,
}

/// Where run `key` writes its handoff, `$PATCHBAY_HANDOFF`:
/// `<workdir>/.patchbay/handoffs/<seq>-<step>[.l<lane>]-r<n>.md`, with `seq`
/// the run's `RunSpawned` order in the patch, two digits at least (D24).
pub fn handoff_path(workdir: &Path, seq: u32, key: &RunKey) -> PathBuf {
    let mut name = format!("{seq:02}");
    // A run under another is named by its own segment, the last one.
    if let Some(run) = key.path.last() {
        name.push_str(&format!("-{}", run.step));
        if let Some(lane) = run.lane {
            name.push_str(&format!(".l{lane}"));
        }
        name.push_str(&format!("-r{}", run.n));
    }
    name.push_str(".md");
    workdir.join(".patchbay").join("handoffs").join(name)
}

/// The `##` sections of a handoff: each heading, trimmed, and whether its
/// body has more than whitespace.
/// Frontmatter between `---` lines at the top is skipped, `#` and `###`
/// lines are body, and so is anything inside a code fence.
pub(crate) fn sections(text: &str) -> Vec<(String, bool)> {
    let mut sections: Vec<(String, bool)> = Vec::new();
    let mut fenced = false;
    for line in without_frontmatter(text) {
        let heading = line
            .strip_prefix("##")
            .filter(|rest| !fenced && (rest.is_empty() || rest.starts_with([' ', '\t'])));
        if let Some(heading) = heading {
            sections.push((heading.trim().to_string(), false));
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fenced = !fenced;
        }
        if let Some((_, filled)) = sections.last_mut()
            && !line.trim().is_empty()
        {
            *filled = true;
        }
    }
    sections
}

/// The lines after the frontmatter, when the text opens with one.
fn without_frontmatter(text: &str) -> Vec<&str> {
    let lines: Vec<&str> = text.lines().collect();
    let fence = |line: &&str| line.trim_end() == "---";
    if lines.first().is_some_and(fence)
        && let Some(close) = lines.iter().skip(1).position(fence)
    {
        // `close` counts from the line after the opening `---`.
        return lines[close + 2..].to_vec();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LaneId, PhaseNumber, RunNumber, RunSegment, StepId};

    fn segment(step: &str, lane: Option<u32>, n: u32) -> RunSegment {
        RunSegment {
            lane: lane.map(LaneId::new),
            step: StepId::new(step).unwrap(),
            n: RunNumber::new(n).unwrap(),
        }
    }

    fn key(path: Vec<RunSegment>) -> RunKey {
        RunKey {
            phase: PhaseNumber::FIRST,
            path,
        }
    }

    fn section(heading: &str, filled: bool) -> (String, bool) {
        (heading.to_string(), filled)
    }

    #[test]
    fn handoff_path_formats_seq_step_run_and_lane() {
        let workdir = Path::new("/worktrees/rate-limit");
        let impl_2 = key(vec![segment("impl", None, 2)]);
        let lane = key(vec![
            segment("research", None, 1),
            segment("reader", Some(2), 1),
        ]);

        let paths = [
            handoff_path(workdir, 3, &impl_2),
            handoff_path(workdir, 7, &lane),
            handoff_path(workdir, 123, &impl_2),
        ];

        assert_eq!(
            paths,
            [
                PathBuf::from("/worktrees/rate-limit/.patchbay/handoffs/03-impl-r2.md"),
                PathBuf::from("/worktrees/rate-limit/.patchbay/handoffs/07-reader.l2-r1.md"),
                PathBuf::from("/worktrees/rate-limit/.patchbay/handoffs/123-impl-r2.md"),
            ]
        );
    }

    #[test]
    fn handoff_sections_parse_headings_and_emptiness() {
        let text = "---\n\
                    ## Not a section\n\
                    outcome: success\n\
                    ---\n\
                    # Title\n\
                    ## What I did  \n\
                    ### Details\n\
                    \n\
                    ##   Known gaps\n\
                    \t \n\
                    ## For the next step\n\
                    Run the tests.\n";

        let parsed = sections(text);

        assert_eq!(
            parsed,
            [
                section("What I did", true),
                section("Known gaps", false),
                section("For the next step", true),
            ]
        );
    }

    #[test]
    fn a_heading_inside_a_code_fence_is_body() {
        let text = "## What I did\n```md\n## Known gaps\n```\n";

        let parsed = sections(text);

        assert_eq!(parsed, [section("What I did", true)]);
    }

    #[test]
    fn text_before_the_first_heading_belongs_to_no_section() {
        let parsed = sections("Some notes.\n## Known gaps\n");

        assert_eq!(parsed, [section("Known gaps", false)]);
    }
}
