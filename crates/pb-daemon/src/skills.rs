//! A step's skill (D51): where its folder is, whether it is there, and the
//! per-run `patchbay` plugin that links it for Claude Code.

use std::path::{Path, PathBuf};

use pb_core::{RunKey, SkillRef, ValidWorkflow};
use thiserror::Error;

use crate::workflow_file::WorkflowFileError;

/// A skill with no `SKILL.md` where it should be.
#[derive(Debug, Error)]
#[error("skill `{skill}` isn't there: no SKILL.md in {}", looked_at(.looked))]
pub(crate) struct MissingSkill {
    pub(crate) skill: SkillRef,
    pub(crate) looked: Vec<PathBuf>,
}

fn looked_at(paths: &[PathBuf]) -> String {
    let shown: Vec<String> = paths
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    shown.join(" or ")
}

/// Where a step's skill is: `project:` is the workdir's `.claude/skills/<name>/`
/// if it has a `SKILL.md`, else the checkout's; `library:` is
/// `<home>/.patchbay/skills/<name>/`. The error names the paths looked at.
pub(crate) fn skill_folder(
    skill: &SkillRef,
    workdir: Option<&Path>,
    repo: &Path,
    home: &Path,
) -> Result<PathBuf, MissingSkill> {
    let _ = (skill, workdir, repo, home);
    todo!()
}

/// Whether every agent and route step's skill resolves.
pub(crate) fn skills_present(
    workflow: &ValidWorkflow,
    workdir: Option<&Path>,
    repo: &Path,
    home: &Path,
) -> Result<(), WorkflowFileError> {
    let _ = (workflow, workdir, repo, home);
    todo!()
}

/// Writes run `key`'s `patchbay` plugin to `plugin`, linking `skill`'s
/// `folder`, over whatever an earlier launch of the run left there.
pub(crate) fn write_run_plugin(
    plugin: &Path,
    skill: &SkillRef,
    folder: &Path,
) -> std::io::Result<()> {
    let _ = (plugin, skill, folder);
    todo!()
}

/// `<patch dir>/runs/<seq>-<step>-r<n>/plugin`, the run's own plugin folder.
pub(crate) fn run_plugin_dir(patch_dir: &Path, seq: u32, key: &RunKey) -> PathBuf {
    let _ = (patch_dir, seq, key);
    todo!()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    fn skill(text: &str) -> SkillRef {
        SkillRef::new(text).expect("a skill ref")
    }

    fn skill_in(root: &Path, relative: &str, name: &str) -> PathBuf {
        let folder = root.join(relative).join(name);
        fs::create_dir_all(&folder).expect("skill folder");
        fs::write(folder.join("SKILL.md"), "# skill\n").expect("SKILL.md");
        folder
    }

    #[test]
    fn skill_ref_resolves_to_project_or_library_folder() {
        let tmp = TempDir::new().expect("temp dir");
        let (repo, home) = (tmp.path().join("repo"), tmp.path().join("home"));
        let review = skill_in(&repo, ".claude/skills", "review");
        let tidy = skill_in(&home, ".patchbay/skills", "tidy");

        let project = skill_folder(&skill("project:review"), None, &repo, &home);
        let library = skill_folder(&skill("library:tidy"), None, &repo, &home);

        assert_eq!(project.expect("project skill"), review);
        assert_eq!(library.expect("library skill"), tidy);
    }

    #[test]
    fn workdir_copy_of_a_skill_wins() {
        let tmp = TempDir::new().expect("temp dir");
        let (repo, workdir, home) = (
            tmp.path().join("repo"),
            tmp.path().join("work"),
            tmp.path().join("home"),
        );
        skill_in(&repo, ".claude/skills", "review");
        let edited = skill_in(&workdir, ".claude/skills", "review");

        let found = skill_folder(&skill("project:review"), Some(&workdir), &repo, &home);

        assert_eq!(found.expect("a skill"), edited);
    }

    #[test]
    fn uncommitted_project_skill_falls_back_to_the_checkout() {
        let tmp = TempDir::new().expect("temp dir");
        let (repo, workdir, home) = (
            tmp.path().join("repo"),
            tmp.path().join("work"),
            tmp.path().join("home"),
        );
        let only_here = skill_in(&repo, ".claude/skills", "review");
        fs::create_dir_all(&workdir).expect("workdir");

        let found = skill_folder(&skill("project:review"), Some(&workdir), &repo, &home);

        assert_eq!(found.expect("a skill"), only_here);
    }

    #[test]
    fn folder_without_skill_md_is_missing() {
        let tmp = TempDir::new().expect("temp dir");
        let (repo, home) = (tmp.path().join("repo"), tmp.path().join("home"));
        fs::create_dir_all(repo.join(".claude/skills/review")).expect("empty folder");

        let found = skill_folder(&skill("project:review"), None, &repo, &home);

        let error = found.expect_err("no SKILL.md");
        assert!(
            error.to_string().contains(".claude/skills/review"),
            "{error}"
        );
    }

    #[test]
    fn plugin_links_the_skill_and_is_rewritten_for_a_new_launch() {
        let tmp = TempDir::new().expect("temp dir");
        let first = skill_in(tmp.path(), "a", "review");
        let second = skill_in(tmp.path(), "b", "review");
        let plugin = tmp.path().join("run").join("plugin");
        let review = skill("project:review");

        write_run_plugin(&plugin, &review, &first).expect("first write");
        write_run_plugin(&plugin, &review, &second).expect("second write");

        let manifest = fs::read_to_string(plugin.join(".claude-plugin/plugin.json"));
        assert!(manifest.expect("manifest").contains("patchbay"));
        let linked = fs::read_link(plugin.join("skills/review"));
        assert_eq!(linked.expect("a link"), second);
    }
}
