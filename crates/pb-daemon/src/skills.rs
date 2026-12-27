//! A step's skill (D51): where its folder is, whether it is there, and the
//! per-run `patchbay-worker` plugin that links it for Claude Code.

use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use pb_core::{RunKey, SkillRef, SkillSource, Step, ValidWorkflow, handoff_path};
use pb_harness::claude_code::{PluginFile, run_plugin};
use thiserror::Error;

use crate::workflow_file::WorkflowFileError;

/// A skill with no `SKILL.md` where it should be.
#[derive(Debug, Error)]
pub(crate) enum MissingSkill {
    #[error("skill `{skill}` isn't there: no SKILL.md in {}", looked_at(.looked))]
    NotThere {
        skill: SkillRef,
        looked: Vec<PathBuf>,
    },
    /// Without a home there is no skill library, rather than one under the cwd.
    #[error("skill `{skill}` isn't there: HOME isn't set, so there is no skill library")]
    NoHome { skill: SkillRef },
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
    home: Option<&Path>,
) -> Result<PathBuf, MissingSkill> {
    let name = skill.name().as_str();
    let candidates: Vec<PathBuf> = match skill.source() {
        SkillSource::Library => {
            let home = home.ok_or_else(|| MissingSkill::NoHome {
                skill: skill.clone(),
            })?;
            vec![home.join(".patchbay").join("skills").join(name)]
        }
        // The worktree is made from HEAD, so an uncommitted skill is only in the checkout.
        _ => workdir
            .into_iter()
            .chain([repo])
            .map(|root| root.join(".claude").join("skills").join(name))
            .collect(),
    };
    match candidates
        .iter()
        .find(|folder| folder.join("SKILL.md").is_file())
    {
        Some(folder) => Ok(folder.clone()),
        None => Err(MissingSkill::NotThere {
            skill: skill.clone(),
            looked: candidates,
        }),
    }
}

/// The skill an agent or route step names.
pub(crate) fn skill_of(step: &Step) -> Option<&SkillRef> {
    match step {
        Step::Agent(agent) => agent.skill.as_ref(),
        Step::Route(route) => route.skill.as_ref(),
        _ => None,
    }
}

/// The person's home folder, where the skill library is; read once by the
/// command that carries a patch. None when `HOME` is unset or empty.
pub(crate) fn user_home() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// Whether every agent and route step's skill resolves.
pub(crate) fn skills_present(
    workflow: &ValidWorkflow,
    workdir: Option<&Path>,
    repo: &Path,
    home: Option<&Path>,
) -> Result<(), WorkflowFileError> {
    for step in &workflow.workflow().steps {
        if let Some(skill) = skill_of(step) {
            skill_folder(skill, workdir, repo, home).map_err(|missing| {
                WorkflowFileError::Invalid(format!("step `{}`: {missing}", step.id()))
            })?;
        }
    }
    let conductor = workflow.workflow().conductor.as_ref();
    if let Some(skill) = conductor.and_then(|table| table.skill.as_ref()) {
        skill_folder(skill, workdir, repo, home)
            .map_err(|missing| WorkflowFileError::Invalid(format!("`[conductor]`: {missing}")))?;
    }
    Ok(())
}

/// Writes the run's `patchbay` plugin to `plugin`, linking `skill`'s `folder`,
/// over whatever an earlier launch of the run left there.
pub(crate) fn write_run_plugin(plugin: &Path, skill: &SkillRef, folder: &Path) -> io::Result<()> {
    // A relative link would resolve from inside the plugin folder.
    let folder = folder.canonicalize()?;
    match fs::remove_dir_all(plugin) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    for file in run_plugin(skill, &folder).files {
        match file {
            PluginFile::Text { path, text } => {
                let path = plugin.join(path);
                make_parent(&path)?;
                fs::write(path, text)?;
            }
            PluginFile::Link { path, target } => {
                let path = plugin.join(path);
                make_parent(&path)?;
                symlink(target, path)?;
            }
            // A run must not start without part of its plugin (hooks, #204).
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("a plugin file this daemon can't write: {other:?}"),
                ));
            }
        }
    }
    Ok(())
}

fn make_parent(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(parent) => fs::create_dir_all(parent),
        None => Ok(()),
    }
}

/// `<patch dir>/runs/<seq>-<step>-r<n>/plugin`, the run's own plugin folder.
pub(crate) fn run_plugin_dir(patch_dir: &Path, seq: u32, key: &RunKey) -> PathBuf {
    // The handoff's file name already tells the run apart, lane and all.
    let handoff = handoff_path(Path::new(""), seq, key);
    let run = handoff.file_stem().unwrap_or_default();
    patch_dir.join("runs").join(run).join("plugin")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    /// A temp dir and its canonical path (macOS temp dirs sit behind a symlink).
    fn temp() -> (TempDir, PathBuf) {
        let tmp = TempDir::new().expect("temp dir");
        let root = tmp.path().canonicalize().expect("canonical temp dir");
        (tmp, root)
    }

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
        let (_tmp, root) = temp();
        let (repo, home) = (root.join("repo"), root.join("home"));
        let review = skill_in(&repo, ".claude/skills", "review");
        let tidy = skill_in(&home, ".patchbay/skills", "tidy");

        let project = skill_folder(&skill("project:review"), None, &repo, Some(&home));
        let library = skill_folder(&skill("library:tidy"), None, &repo, Some(&home));

        assert_eq!(project.expect("project skill"), review);
        assert_eq!(library.expect("library skill"), tidy);
    }

    #[test]
    fn workdir_copy_of_a_skill_wins() {
        let (_tmp, root) = temp();
        let (repo, workdir, home) = (root.join("repo"), root.join("work"), root.join("home"));
        skill_in(&repo, ".claude/skills", "review");
        let edited = skill_in(&workdir, ".claude/skills", "review");

        let found = skill_folder(&skill("project:review"), Some(&workdir), &repo, Some(&home));

        assert_eq!(found.expect("a skill"), edited);
    }

    #[test]
    fn uncommitted_project_skill_falls_back_to_the_checkout() {
        let (_tmp, root) = temp();
        let (repo, workdir, home) = (root.join("repo"), root.join("work"), root.join("home"));
        let only_here = skill_in(&repo, ".claude/skills", "review");
        fs::create_dir_all(&workdir).expect("workdir");

        let found = skill_folder(&skill("project:review"), Some(&workdir), &repo, Some(&home));

        assert_eq!(found.expect("a skill"), only_here);
    }

    #[test]
    fn folder_without_skill_md_is_missing() {
        let (_tmp, root) = temp();
        let (repo, home) = (root.join("repo"), root.join("home"));
        fs::create_dir_all(repo.join(".claude/skills/review")).expect("empty folder");

        let found = skill_folder(&skill("project:review"), None, &repo, Some(&home));

        let error = found.expect_err("no SKILL.md");
        assert!(
            error.to_string().contains(".claude/skills/review"),
            "{error}"
        );
    }

    #[test]
    fn plugin_links_the_skill_and_is_rewritten_for_a_new_launch() {
        let (_tmp, root) = temp();
        let first = skill_in(&root, "a", "review");
        let second = skill_in(&root, "b", "review");
        let plugin = root.join("run").join("plugin");
        let review = skill("project:review");

        write_run_plugin(&plugin, &review, &first).expect("first write");
        write_run_plugin(&plugin, &review, &second).expect("second write");

        let manifest = fs::read_to_string(plugin.join(".claude-plugin/plugin.json"));
        assert!(manifest.expect("manifest").contains("patchbay-worker"));
        let linked = fs::read_link(plugin.join("skills/review"));
        assert_eq!(linked.expect("a link"), second);
    }

    #[test]
    fn skill_gone_before_the_plugin_is_written_is_an_error() {
        let (_tmp, root) = temp();
        let folder = skill_in(&root, "a", "review");
        fs::remove_dir_all(&folder).expect("skill removed");
        let plugin = root.join("run").join("plugin");

        let written = write_run_plugin(&plugin, &skill("project:review"), &folder);

        assert!(written.is_err());
        assert!(!plugin.join("skills/review").exists());
    }
}
