//! `patchbayd start <workflow.toml> "<brief>"`: validates the workflow, opens
//! a patch and carries it in the foreground, answering its asks with lines
//! typed on stdin, until it closes or stdin ends (D34).

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::Args;
use pb_core::{
    Autonomy, Branch, Brief, Driver, PatchCommand, PatchName, ValidWorkflow, WorkdirSpec,
};
use pb_git::{Git, GitCli, GitError, branch_name_is_valid, default_worktree_path, top_level};
use pb_harness::claude_code::claude_program;

use crate::answering::carry_answering;
use crate::carry::{CarriedPatch, Clock, Ids, World};
use crate::foreground::{RandomIds, RepoRestorePoints, StdinAnswers, SystemClock, TerminalLines};
use crate::headless::ForegroundClaude;
use crate::log::{PatchLog, data_dir};
use crate::login_env::StepEnvironment;
use crate::name;
use crate::recording::Recordings;
use crate::shell::ForegroundShell;
use crate::skills::{skills_present, user_home};
use crate::stop::Ending;
use crate::workflow_file::{WorkflowFileError, load, runs_claude, warn};

/// What `patchbayd start` takes.
#[derive(Args)]
pub(crate) struct StartArgs {
    /// The workflow file, e.g. `.patchbay/workflows/check.toml`.
    workflow: PathBuf,
    /// The issue or note the patch carries out.
    brief: String,
    /// The repo the patch works on; the current directory by default.
    #[arg(long)]
    repo: Option<PathBuf>,
    /// The patch's name; a slug of the brief by default.
    #[arg(long)]
    name: Option<String>,
    /// How much the patch's agents may do without asking: `manual`, `auto`
    /// (the harness decides what is safe) or `bypass`.
    #[arg(long, default_value = "auto", value_parser = autonomy)]
    autonomy: Autonomy,
}

/// An autonomy by its name.
fn autonomy(name: &str) -> Result<Autonomy, String> {
    match name {
        "manual" => Ok(Autonomy::Manual),
        "auto" => Ok(Autonomy::Auto),
        "bypass" => Ok(Autonomy::Bypass),
        other => Err(format!("`{other}` is not one of manual, auto, bypass")),
    }
}

/// Why `start` ended before the patch closed or stdin ended.
pub(crate) enum StartError {
    /// The workflow or the arguments are wrong; nothing was written. Exit 2.
    Invalid(String),
    /// Anything else. Exit 1.
    Other(anyhow::Error),
}

impl From<WorkflowFileError> for StartError {
    fn from(error: WorkflowFileError) -> Self {
        match error {
            WorkflowFileError::Invalid(message) => Self::Invalid(message),
            unreadable @ WorkflowFileError::Unreadable { .. } => Self::Other(unreadable.into()),
        }
    }
}

impl From<anyhow::Error> for StartError {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

/// Runs `start`: exit 0 once the patch is closed or stdin ends at an ask, 2 for an invalid
/// workflow or bad arguments, 1 for any other error.
pub(crate) fn run(args: StartArgs, ending: &Ending) -> ExitCode {
    match start(args, ending) {
        Ok(()) => ExitCode::SUCCESS,
        Err(StartError::Invalid(message)) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
        Err(StartError::Other(error)) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn start(args: StartArgs, ending: &Ending) -> Result<(), StartError> {
    let workflow = load(&args.workflow)?;
    let environment = StepEnvironment::new(ending);
    warn(&workflow);
    let wanted = match &args.name {
        Some(name) => PatchName::new(name.as_str())
            .map_err(|error| StartError::Invalid(format!("--name: {error}")))?,
        None => name::slug(&args.brief),
    };
    let repo = match &args.repo {
        Some(repo) => repo.clone(),
        None => env::current_dir().context("couldn't read the current directory")?,
    };
    let data = data_dir()?;
    let checked = check(workflow, &repo, (&environment, ending))?;
    let name = free_name(&data, &checked.repo, &wanted, Taken::default())?;
    open_and_carry(
        checked.workflow,
        (Brief::new(args.brief), args.autonomy),
        &data,
        &checked.repo,
        &name,
        (&environment, &checked.program, ending),
        checked.home.as_deref(),
    )?;
    Ok(())
}

/// A start that was checked and is ready to open.
pub(crate) struct Checked {
    pub(crate) workflow: ValidWorkflow,
    /// The repo's top level.
    pub(crate) repo: PathBuf,
    /// The `claude` to run.
    pub(crate) program: PathBuf,
    pub(crate) home: Option<PathBuf>,
}

/// Checks what a start needs before it writes anything: the repo, the
/// workflow's skills and `claude`. The name comes after, from [`free_name`].
pub(crate) fn check(
    workflow: ValidWorkflow,
    repo: &Path,
    (environment, ending): (&StepEnvironment, &Ending),
) -> Result<Checked, StartError> {
    let repo = repo_top_level(repo)?;
    let home = user_home();
    skills_present(&workflow, None, &repo, home.as_deref())?;
    // Found now, so a workflow that can't run is refused before it opens; after
    // the skills, so a missing skill is named even where `claude` isn't there.
    let program = if runs_claude(&workflow) {
        ForegroundClaude::new(environment, ending)
            .find()
            .map_err(StartError::Invalid)?
    } else {
        claude_program(env::var_os("PATCHBAY_CLAUDE").as_deref())
    };
    Ok(Checked {
        workflow,
        repo,
        program,
        home,
    })
}

/// The top level of the repo `repo` is in; a folder that isn't there or isn't
/// in git is a bad argument.
pub(crate) fn repo_top_level(repo: &Path) -> Result<PathBuf, StartError> {
    // A repo that isn't there is a bad argument, like one outside git.
    let repo = repo.canonicalize().map_err(|error| {
        StartError::Invalid(format!(
            "repo {}: couldn't find the repo: {error}",
            repo.display()
        ))
    })?;
    // Started from a subfolder, the patch is still of the whole repo, `.claude/skills` and all.
    top_level(&repo).map_err(|error| match error {
        GitError::NotARepo { .. } => {
            StartError::Invalid(format!("repo {}: {error}", repo.display()))
        }
        _ => StartError::Other(error.into()),
    })
}

/// What patches already listed have taken, besides what is on disk.
#[derive(Default, Clone, Copy)]
pub(crate) struct Taken<'a> {
    /// Every listed patch's name.
    pub(crate) names: &'a [String],
    /// The branches listed patches of this repo have.
    pub(crate) branches: &'a [String],
}

impl Taken<'_> {
    fn branch(&self, branch: &Branch) -> bool {
        self.branches.iter().any(|taken| taken == branch.as_str())
    }
}

/// The first free name from `wanted` on: chosen before the patch opens, since
/// a taken name in the log would fail the same way on every retry. A repo
/// outside git is a bad argument, refused before anything is written.
pub(crate) fn free_name(
    data: &Path,
    repo: &Path,
    wanted: &PatchName,
    taken: Taken<'_>,
) -> Result<PatchName, StartError> {
    let git = GitCli;
    name::first_free(wanted, |candidate| {
        let path = default_worktree_path(data, repo, candidate);
        let listed = taken.names.iter().any(|name| name == candidate.as_str());
        let branch = branch(candidate);
        Ok(listed || taken.branch(&branch) || git.branch_exists(repo, &branch)? || path.exists())
    })
    .map_err(|error| match error.downcast_ref::<GitError>() {
        Some(not_a_repo @ GitError::NotARepo { .. }) => {
            StartError::Invalid(format!("repo {}: {not_a_repo}", repo.display()))
        }
        _ => StartError::Other(error),
    })
}

/// `wanted`, when git can make it and no branch or listed patch has it yet:
/// an existing branch is never reused, and a refusal writes nothing.
pub(crate) fn free_branch(
    repo: &Path,
    wanted: Branch,
    taken: Taken<'_>,
) -> Result<Branch, StartError> {
    let refused = |why: &str| StartError::Invalid(format!("branch `{}` {why}", wanted.as_str()));
    if !branch_name_is_valid(repo, &wanted).map_err(anyhow::Error::from)? {
        return Err(refused("is not a name git can give a branch"));
    }
    if taken.branch(&wanted)
        || GitCli
            .branch_exists(repo, &wanted)
            .map_err(anyhow::Error::from)?
    {
        return Err(refused("is taken"));
    }
    Ok(wanted)
}

/// Opens the patch as `name` and carries it, printing each ask it waits on
/// and answering it with a line from stdin, until it closes or stdin ends.
fn open_and_carry(
    workflow: ValidWorkflow,
    (brief, autonomy): (Brief, Autonomy),
    data: &Path,
    repo: &Path,
    name: &PatchName,
    (environment, program, ending): (&StepEnvironment, &Path, &Ending),
    home: Option<&Path>,
) -> anyhow::Result<()> {
    let git = GitCli;
    let clock = SystemClock;
    let mut ids = RandomIds;
    let patch = ids.patch();
    let mut log = PatchLog::create(data, patch)?;
    let restore_points = RepoRestorePoints::of_patch(data, patch);
    let open = PatchCommand::Open {
        patch,
        name: name.clone(),
        driver: Driver::Workflow(Box::new(workflow)),
        brief,
        workdir: WorkdirSpec::Worktree {
            repo: repo.to_path_buf(),
            path: default_worktree_path(data, repo, name),
        },
        branch: branch(name),
        autonomy,
        now: clock.now(),
    };
    let mut world = World {
        clock: &clock,
        ids: &mut ids,
        git: &git,
        restore_points: &restore_points,
        ending,
        shells: &mut ForegroundShell::new(environment, ending),
        agents: &mut ForegroundClaude::new(environment, ending),
        claude: program,
        events: &mut TerminalLines,
        recordings: &Recordings::new(data),
        run: None,
        live: None,
        data,
        home,
    };
    let mut carried = CarriedPatch::fold(&log)?;
    carried.record(&mut log, &mut world, open)?;
    let mut answers = StdinAnswers;
    carry_answering(&mut carried, &mut log, &mut world, &mut answers)
}

/// `pb/<name>`.
pub(crate) fn branch(name: &PatchName) -> Branch {
    Branch::new(format!("pb/{name}"))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::process::Command;
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::carry::{Carried, ShellDone, ShellEnd, ShellRun, ShellRuns};
    use crate::stop::Endings;

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=QA", "-c", "user.email=qa@patchbay.invalid"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?}");
    }

    fn until_exists(path: &Path) {
        while !path.exists() {
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The text of the one log whose patch is on branch `pb/<name>`.
    fn log_of(data: &Path, name: &str) -> String {
        let branch = format!("pb/{name}");
        fs::read_dir(data.join("patches"))
            .expect("patches")
            .map(|entry| fs::read_to_string(entry.expect("entry").path().join("log.jsonl")))
            .map(|text| text.expect("log"))
            .find(|text| text.contains(&format!("\"{branch}\"")))
            .expect("the patch's log")
    }

    /// Carries a one-step shell workflow running `command` as patch `name`, on a thread.
    fn carry(
        dir: &Path,
        repo: &Path,
        name: &str,
        command: &str,
        ending: &Ending,
    ) -> thread::JoinHandle<anyhow::Result<()>> {
        let file = dir.join(format!("{name}.toml"));
        fs::write(
            &file,
            format!(
                "name = \"Check\"\nstart = \"test\"\n\n[[step]]\nid = \"test\"\nkind = \"shell\"\ncommand = '''{command}'''\n"
            ),
        )
        .expect("workflow");
        let workflow = load(&file).expect("valid workflow");
        let (data, repo, ending) = (dir.join("data"), repo.to_path_buf(), ending.clone());
        let name = PatchName::new(name).expect("name");
        thread::spawn(move || {
            let environment = StepEnvironment::fixed(vec![(
                OsString::from("PATH"),
                OsString::from("/usr/bin:/bin"),
            )]);
            open_and_carry(
                workflow,
                (Brief::new("qa".to_owned()), Autonomy::Manual),
                &data,
                &repo,
                &name,
                (&environment, Path::new("claude"), &ending),
                None,
            )
        })
    }

    #[test]
    fn ending_one_carried_patch_leaves_its_run_live_and_records_the_others_end() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let repo = dir.join("repo");
        fs::create_dir(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let (one, other) = (Ending::new(), Ending::new());
        let (one_runs, other_runs, go) = (dir.join("one"), dir.join("other"), dir.join("go"));
        let ended = carry(
            &dir,
            &repo,
            "one",
            &format!("touch {}; sleep 30", one_runs.display()),
            &one,
        );
        until_exists(&one_runs);
        let running = carry(
            &dir,
            &repo,
            "other",
            &format!(
                "touch {}; while [ ! -e {} ]; do sleep 0.05; done",
                other_runs.display(),
                go.display()
            ),
            &other,
        );
        until_exists(&other_runs);

        one.end();

        ended.join().expect("thread").expect("carry");
        assert!(!running.is_finished());
        fs::write(&go, "").expect("go");
        running.join().expect("thread").expect("carry");
        let (one_log, other_log) = (
            log_of(&dir.join("data"), "one"),
            log_of(&dir.join("data"), "other"),
        );
        assert!(one_log.contains("\"RunSpawned\""), "{one_log}");
        assert!(!one_log.contains("\"RunDone\""), "{one_log}");
        assert!(!one_log.contains("\"RunExited\""), "{one_log}");
        assert!(other_log.contains("\"RunDone\""), "{other_log}");
    }

    #[test]
    fn a_signal_ends_both_carries_with_their_runs_live() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let repo = dir.join("repo");
        fs::create_dir(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let endings = Endings::default();
        let (one, other) = (Ending::new(), Ending::new());
        endings.register(&one);
        endings.register(&other);
        let (one_runs, other_runs) = (dir.join("one"), dir.join("other"));
        let first = carry(
            &dir,
            &repo,
            "one",
            &format!("touch {}; sleep 30", one_runs.display()),
            &one,
        );
        let second = carry(
            &dir,
            &repo,
            "other",
            &format!("touch {}; sleep 30", other_runs.display()),
            &other,
        );
        until_exists(&one_runs);
        until_exists(&other_runs);

        assert!(!endings.on_signal());

        first.join().expect("thread").expect("carry");
        second.join().expect("thread").expect("carry");
        for name in ["one", "other"] {
            let log = log_of(&dir.join("data"), name);
            assert!(log.contains("\"RunSpawned\""), "{log}");
            assert!(!log.contains("\"RunDone\""), "{log}");
            assert!(!log.contains("\"RunExited\""), "{log}");
        }
    }

    /// Fails its first step and ends its patch as it returns, as a signal
    /// between two steps would; passes every later step.
    struct EndsAfterTheFirstStep {
        ending: Ending,
        runs: usize,
    }

    impl ShellRuns for EndsAfterTheFirstStep {
        fn run(&mut self, _run: ShellRun<'_>) -> ShellDone {
            self.runs += 1;
            let end = if self.runs == 1 {
                self.ending.end();
                ShellEnd::Exit(1)
            } else {
                ShellEnd::Exit(0)
            };
            ShellDone {
                end,
                tail: Vec::new(),
            }
        }
    }

    #[test]
    fn a_patch_ended_between_steps_starts_no_new_run() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let repo = dir.join("repo");
        fs::create_dir(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let file = dir.join("fix.toml");
        fs::write(
            &file,
            "name = \"Fix\"\nstart = \"test\"\n\n[[step]]\nid = \"test\"\nkind = \"shell\"\ncommand = \"exit 1\"\n\n[[step]]\nid = \"fix\"\nkind = \"shell\"\ncommand = \"true\"\n\n[[edge]]\nfrom = \"test\"\nto = \"fix\"\non = \"fail\"\n",
        )
        .expect("workflow");
        let workflow = load(&file).expect("valid workflow");
        let data = dir.join("data");
        let ending = Ending::new();
        let (git_cli, clock, mut ids) = (GitCli, SystemClock, RandomIds);
        let patch = ids.patch();
        let mut log = PatchLog::create(&data, patch).expect("log");
        let restore_points = RepoRestorePoints::of_patch(&data, patch);
        let environment = StepEnvironment::fixed(Vec::new());
        let name = PatchName::new("idle").expect("name");
        let open = PatchCommand::Open {
            patch,
            name: name.clone(),
            driver: Driver::Workflow(Box::new(workflow)),
            brief: Brief::new("qa".to_owned()),
            workdir: WorkdirSpec::Worktree {
                repo: repo.clone(),
                path: default_worktree_path(&data, &repo, &name),
            },
            branch: branch(&name),
            autonomy: Autonomy::Manual,
            now: clock.now(),
        };
        let mut world = World {
            clock: &clock,
            ids: &mut ids,
            git: &git_cli,
            restore_points: &restore_points,
            ending: &ending,
            shells: &mut EndsAfterTheFirstStep {
                ending: ending.clone(),
                runs: 0,
            },
            agents: &mut ForegroundClaude::new(&environment, &ending),
            claude: Path::new("claude"),
            events: &mut TerminalLines,
            recordings: &Recordings::new(&data),
            run: None,
            live: None,
            data: &data,
            home: None,
        };
        let mut carried = CarriedPatch::fold(&log).expect("fold");
        carried.record(&mut log, &mut world, open).expect("open");

        let carried = carried.carry(&mut log, &mut world).expect("carry");

        assert!(matches!(carried, Carried::Stopped));
        let log = log_of(&data, "idle");
        // The edge records the next run with the first one's end; its terminal never starts.
        assert_eq!(log.matches("\"TerminalStarted\"").count(), 1, "{log}");
    }

    /// Every step exits 0.
    struct Passes;

    impl ShellRuns for Passes {
        fn run(&mut self, _run: ShellRun<'_>) -> ShellDone {
            ShellDone {
                end: ShellEnd::Exit(0),
                tail: Vec::new(),
            }
        }
    }

    /// Opens a two-step shell patch `name` (test fails, then fix) and carries it with
    /// `shells`, `ending` already asked or not; the carry's end and the patch's log.
    fn open_and_carry_fix(
        dir: &Path,
        name: &str,
        ending: &Ending,
        shells: &mut dyn ShellRuns,
    ) -> (Carried, pb_core::PatchId) {
        let repo = dir.join("repo");
        if !repo.exists() {
            fs::create_dir(&repo).expect("repo");
            git(&repo, &["init", "-q", "-b", "main"]);
            git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        }
        let file = dir.join("fix.toml");
        fs::write(
            &file,
            "name = \"Fix\"\nstart = \"test\"\n\n[[step]]\nid = \"test\"\nkind = \"shell\"\ncommand = \"exit 1\"\n\n[[step]]\nid = \"fix\"\nkind = \"shell\"\ncommand = \"true\"\n\n[[edge]]\nfrom = \"test\"\nto = \"fix\"\non = \"fail\"\n",
        )
        .expect("workflow");
        let workflow = load(&file).expect("valid workflow");
        let data = dir.join("data");
        let (git_cli, clock, mut ids) = (GitCli, SystemClock, RandomIds);
        let patch = ids.patch();
        let mut log = PatchLog::create(&data, patch).expect("log");
        let restore_points = RepoRestorePoints::of_patch(&data, patch);
        let environment = StepEnvironment::fixed(Vec::new());
        let name = PatchName::new(name).expect("name");
        let open = PatchCommand::Open {
            patch,
            name: name.clone(),
            driver: Driver::Workflow(Box::new(workflow)),
            brief: Brief::new("qa".to_owned()),
            workdir: WorkdirSpec::Worktree {
                repo: repo.clone(),
                path: default_worktree_path(&data, &repo, &name),
            },
            branch: branch(&name),
            autonomy: Autonomy::Manual,
            now: clock.now(),
        };
        let mut world = World {
            clock: &clock,
            ids: &mut ids,
            git: &git_cli,
            restore_points: &restore_points,
            ending,
            shells,
            agents: &mut ForegroundClaude::new(&environment, ending),
            claude: Path::new("claude"),
            events: &mut TerminalLines,
            recordings: &Recordings::new(&data),
            run: None,
            live: None,
            data: &data,
            home: None,
        };
        let mut carried = CarriedPatch::fold(&log).expect("fold");
        carried.record(&mut log, &mut world, open).expect("open");
        (carried.carry(&mut log, &mut world).expect("carry"), patch)
    }

    /// Carries patch `patch`'s log on, as `resume` does, with a fresh handle.
    fn carry_on(dir: &Path, patch: pb_core::PatchId, shells: &mut dyn ShellRuns) -> Carried {
        let data = dir.join("data");
        let mut log = PatchLog::open_locked(&data, patch).expect("log");
        let (git_cli, clock, mut ids) = (GitCli, SystemClock, RandomIds);
        let restore_points = RepoRestorePoints::of_patch(&data, patch);
        let environment = StepEnvironment::fixed(Vec::new());
        let ending = Ending::new();
        let mut world = World {
            clock: &clock,
            ids: &mut ids,
            git: &git_cli,
            restore_points: &restore_points,
            ending: &ending,
            shells,
            agents: &mut ForegroundClaude::new(&environment, &ending),
            claude: Path::new("claude"),
            events: &mut TerminalLines,
            recordings: &Recordings::new(&data),
            run: None,
            live: None,
            data: &data,
            home: None,
        };
        let mut carried = CarriedPatch::fold(&log).expect("fold");
        carried.carry(&mut log, &mut world).expect("carry")
    }

    #[test]
    fn a_patch_ended_before_its_workdir_makes_none_and_carries_on_later() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let ending = Ending::new();
        ending.end();

        let (carried, patch) = open_and_carry_fix(&dir, "early", &ending, &mut Passes);

        assert!(matches!(carried, Carried::Stopped));
        let log = log_of(&dir.join("data"), "early");
        assert!(!log.contains("\"WorkdirReady\""), "{log}");
        assert!(!log.contains("\"TerminalStarted\""), "{log}");
        let carried = carry_on(&dir, patch, &mut Passes);
        assert!(matches!(carried, Carried::Waits(_)));
        let log = log_of(&dir.join("data"), "early");
        assert_eq!(log.matches("\"WorkdirReady\"").count(), 1, "{log}");
        assert_eq!(log.matches("\"TerminalStarted\"").count(), 1, "{log}");
    }

    #[test]
    fn a_patch_ended_between_steps_carries_its_next_run_on_later() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let ending = Ending::new();
        let mut shells = EndsAfterTheFirstStep {
            ending: ending.clone(),
            runs: 0,
        };
        let (carried, patch) = open_and_carry_fix(&dir, "between", &ending, &mut shells);
        assert!(matches!(carried, Carried::Stopped));

        let carried = carry_on(&dir, patch, &mut Passes);

        assert!(matches!(carried, Carried::Waits(_)));
        let log = log_of(&dir.join("data"), "between");
        // The fix step's run, spawned with the edge, gets its terminal now.
        assert_eq!(log.matches("\"TerminalStarted\"").count(), 2, "{log}");
        assert_eq!(log.matches("\"RunSpawned\"").count(), 2, "{log}");
    }

    /// Tells, at each ask a run opens, whether the run's recording already
    /// ends with its done frame.
    struct DoneBeforeAsk {
        recordings: PathBuf,
        terminal: Option<pb_core::TerminalId>,
        done_at_ask: Vec<bool>,
    }

    impl crate::carry::EventSink for DoneBeforeAsk {
        fn event(&mut self, event: &pb_core::PatchEvent) {
            match event {
                pb_core::PatchEvent::TerminalStarted { terminal, .. } => {
                    self.terminal = Some(*terminal);
                }
                pb_core::PatchEvent::AskOpened { .. } => {
                    let Some(terminal) = self.terminal else {
                        return;
                    };
                    let path = self.recordings.join(format!("{terminal}.pbrec"));
                    let text = fs::read_to_string(path).unwrap_or_default();
                    let last = text.lines().last().unwrap_or_default();
                    self.done_at_ask.push(last.contains("\"done\""));
                }
                _ => {}
            }
        }

        fn warning(&mut self, _text: &str) {}
    }

    /// An agent run that starts, says `result` if given one, and ends with `end`.
    struct Agent {
        result: Option<crate::carry::ResultLine>,
        end: ShellEnd,
    }

    impl crate::carry::AgentRuns for Agent {
        fn run(
            &mut self,
            _run: crate::carry::AgentRun,
            on: &mut dyn FnMut(crate::carry::AgentSignal),
        ) -> crate::carry::AgentDone {
            on(crate::carry::AgentSignal::Spawned);
            if let Some(result) = self.result.clone() {
                on(crate::carry::AgentSignal::Result(result));
            }
            crate::carry::AgentDone {
                end: self.end.clone(),
            }
        }
    }

    /// Opens a one-step patch of `step` (TOML) and carries it until it waits,
    /// with `shells` and `agents`; what the sink saw and the recordings' folder.
    fn carry_one_step(
        dir: &Path,
        step: &str,
        shells: &mut dyn ShellRuns,
        agents: &mut dyn crate::carry::AgentRuns,
    ) -> (Vec<bool>, PathBuf) {
        let (done_at_ask, recordings, _) = carry_one_step_logged(dir, step, shells, agents);
        (done_at_ask, recordings)
    }

    /// As `carry_one_step`, with the patch's log as it was left.
    fn carry_one_step_logged(
        dir: &Path,
        step: &str,
        shells: &mut dyn ShellRuns,
        agents: &mut dyn crate::carry::AgentRuns,
    ) -> (Vec<bool>, PathBuf, Vec<pb_core::PatchEvent>) {
        let (carried, done_at_ask, events) = carry_one_step_result(dir, step, shells, agents);
        assert!(matches!(carried, Ok(Carried::Waits(_))));
        (done_at_ask, dir.join("data").join("recordings"), events)
    }

    /// The one step's carry, however it ended, with the frames' order and the log.
    fn carry_one_step_result(
        dir: &Path,
        step: &str,
        shells: &mut dyn ShellRuns,
        agents: &mut dyn crate::carry::AgentRuns,
    ) -> (anyhow::Result<Carried>, Vec<bool>, Vec<pb_core::PatchEvent>) {
        let repo = dir.join("repo");
        fs::create_dir(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let file = dir.join("one.toml");
        fs::write(
            &file,
            format!("name = \"One\"\nstart = \"work\"\n\n[[step]]\nid = \"work\"\n{step}\n"),
        )
        .expect("workflow");
        let workflow = load(&file).expect("valid workflow");
        let data = dir.join("data");
        let ending = Ending::new();
        let (git_cli, clock, mut ids) = (GitCli, SystemClock, RandomIds);
        let patch = ids.patch();
        let mut log = PatchLog::create(&data, patch).expect("log");
        let restore_points = RepoRestorePoints::of_patch(&data, patch);
        let name = PatchName::new("one").expect("name");
        let open = PatchCommand::Open {
            patch,
            name: name.clone(),
            driver: Driver::Workflow(Box::new(workflow)),
            brief: Brief::new("qa".to_owned()),
            workdir: WorkdirSpec::Worktree {
                repo: repo.clone(),
                path: default_worktree_path(&data, &repo, &name),
            },
            branch: branch(&name),
            autonomy: Autonomy::Manual,
            now: clock.now(),
        };
        let mut sink = DoneBeforeAsk {
            recordings: data.join("recordings"),
            terminal: None,
            done_at_ask: Vec::new(),
        };
        let mut world = World {
            clock: &clock,
            ids: &mut ids,
            git: &git_cli,
            restore_points: &restore_points,
            ending: &ending,
            shells,
            agents,
            claude: Path::new("claude"),
            events: &mut sink,
            recordings: &Recordings::new(&data),
            run: None,
            live: None,
            data: &data,
            home: None,
        };
        let mut carried = CarriedPatch::fold(&log).expect("fold");
        carried.record(&mut log, &mut world, open).expect("open");
        let carried = carried.carry(&mut log, &mut world);
        let events = log.read().expect("the log");
        (carried, sink.done_at_ask, events)
    }

    /// An agent run that asks for a permission, has that hook go away, and
    /// asks again before any moment passes: Claude Code timing out its hook
    /// and asking anew. Holds the second hook's end until the run ends.
    #[derive(Default)]
    struct AsksAgainAtOnce {
        second: Option<
            tokio::sync::oneshot::Receiver<Result<pb_proto::RunHookResult, pb_proto::RpcError>>,
        >,
    }

    impl crate::carry::AgentRuns for AsksAgainAtOnce {
        fn run(
            &mut self,
            _run: crate::carry::AgentRun,
            on: &mut dyn FnMut(crate::carry::AgentSignal),
        ) -> crate::carry::AgentDone {
            let request = || {
                pb_proto::RunHookParams::new(
                    pb_core::HarnessId::ClaudeCode,
                    "permission-request",
                    serde_json::json!({
                        "session_id": "s",
                        "tool_name": "Bash",
                        "tool_input": {"command": "cargo publish"},
                        "cwd": "/tmp",
                        "permission_mode": "default",
                    }),
                )
            };
            on(crate::carry::AgentSignal::Spawned);
            let (reply, first) = tokio::sync::oneshot::channel();
            on(crate::carry::AgentSignal::Hook(crate::hooks::HookCall {
                params: request(),
                reply,
            }));
            drop(first);
            let (reply, second) = tokio::sync::oneshot::channel();
            on(crate::carry::AgentSignal::Hook(crate::hooks::HookCall {
                params: request(),
                reply,
            }));
            self.second = Some(second);
            crate::carry::AgentDone {
                end: ShellEnd::Exit(0),
            }
        }
    }

    #[test]
    fn a_permission_request_after_its_hook_went_away_opens_a_new_ask_at_once() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let mut agents = AsksAgainAtOnce::default();

        let (_, _, events) = carry_one_step_logged(
            &dir,
            "kind = \"agent\"\nharness = \"claude-code\"",
            &mut Passes,
            &mut agents,
        );

        let permission_asks: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                pb_core::PatchEvent::AskOpened {
                    ask,
                    kind: pb_core::AskKind::Permission,
                    ..
                } => Some(*ask),
                _ => None,
            })
            .collect();
        assert_eq!(permission_asks.len(), 2, "{events:#?}");
        let denied: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                pb_core::PatchEvent::Answered { ask, .. } => Some(*ask),
                _ => None,
            })
            .collect();
        assert_eq!(denied, [Some(permission_asks[0])], "{events:#?}");
    }

    /// An agent run that holds a permission ask, then has the patch's log go
    /// read-only, so its session's start can't be recorded, and asks again.
    /// Notes whether each hook heard back: the second at once, the first by
    /// the next tick.
    struct AsksOnceTheLogFails {
        data: PathBuf,
        heard: Vec<(&'static str, bool)>,
    }

    impl crate::carry::AgentRuns for AsksOnceTheLogFails {
        fn run(
            &mut self,
            _run: crate::carry::AgentRun,
            on: &mut dyn FnMut(crate::carry::AgentSignal),
        ) -> crate::carry::AgentDone {
            use std::os::unix::fs::PermissionsExt;
            let request = || {
                pb_proto::RunHookParams::new(
                    pb_core::HarnessId::ClaudeCode,
                    "permission-request",
                    serde_json::json!({
                        "session_id": "s",
                        "tool_name": "Bash",
                        "tool_input": {"command": "cargo publish"},
                        "cwd": "/tmp",
                        "permission_mode": "default",
                    }),
                )
            };
            on(crate::carry::AgentSignal::Spawned);
            let (reply, mut first) = tokio::sync::oneshot::channel();
            on(crate::carry::AgentSignal::Hook(crate::hooks::HookCall {
                params: request(),
                reply,
            }));
            for entry in fs::read_dir(self.data.join("patches")).expect("patches") {
                let log = entry.expect("entry").path().join("log.jsonl");
                fs::set_permissions(&log, fs::Permissions::from_mode(0o444)).expect("read-only");
            }
            on(crate::carry::AgentSignal::Stream(
                pb_harness::claude_code::Signal::SessionStarted {
                    session: pb_core::SessionId::new("s".to_owned()).expect("session"),
                    version: "2.0.0".to_owned(),
                },
            ));
            let (reply, mut second) = tokio::sync::oneshot::channel();
            on(crate::carry::AgentSignal::Hook(crate::hooks::HookCall {
                params: request(),
                reply,
            }));
            self.heard.push(("second", second.try_recv().is_ok()));
            on(crate::carry::AgentSignal::Tick);
            self.heard.push(("first", first.try_recv().is_ok()));
            crate::carry::AgentDone {
                end: ShellEnd::Exit(0),
            }
        }
    }

    #[test]
    fn a_log_that_fails_mid_run_lets_every_permission_hook_go() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let mut agents = AsksOnceTheLogFails {
            data: dir.join("data"),
            heard: Vec::new(),
        };

        let (carried, _, _) = carry_one_step_result(
            &dir,
            "kind = \"agent\"\nharness = \"claude-code\"",
            &mut Passes,
            &mut agents,
        );

        assert!(carried.is_err(), "the log failed");
        assert_eq!(agents.heard, [("second", true), ("first", true)]);
    }

    /// The text of the one recording in `recordings`' last frame.
    fn last_frame_text(recordings: &Path) -> String {
        use base64::Engine;
        let entry = fs::read_dir(recordings)
            .expect("recordings")
            .next()
            .expect("a recording")
            .expect("entry");
        let text = fs::read_to_string(entry.path()).expect("recording");
        let line: pb_proto::RecordingLine =
            serde_json::from_str(text.lines().last().expect("a frame")).expect("a line");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(line.frame.bytes_b64)
            .expect("base64");
        String::from_utf8(bytes).expect("text")
    }

    #[test]
    fn a_shell_runs_done_frame_is_written_before_its_ask() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let mut agents = Agent {
            result: None,
            end: ShellEnd::Exit(0),
        };

        let (done_at_ask, _) = carry_one_step(
            &dir,
            "kind = \"shell\"\ncommand = \"exit 1\"",
            &mut Fails,
            &mut agents,
        );

        assert_eq!(done_at_ask, [true]);
    }

    #[test]
    fn an_agent_runs_done_frame_is_written_before_its_ask() {
        for end in [ShellEnd::Exit(0), ShellEnd::Exit(1)] {
            let tmp = tempfile::tempdir().expect("temp dir");
            let dir = tmp.path().canonicalize().expect("canonical");
            let mut agents = Agent { result: None, end };

            let (done_at_ask, _) = carry_one_step(
                &dir,
                "kind = \"agent\"\nharness = \"claude-code\"",
                &mut Passes,
                &mut agents,
            );

            assert_eq!(done_at_ask, [true]);
        }
    }

    #[test]
    fn an_agent_that_says_result_and_exits_non_zero_reads_as_its_exit() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let mut agents = Agent {
            result: Some(crate::carry::ResultLine {
                duration_ms: Some(2_000),
                cost_usd: Some(0.3),
                turns: Some(2),
                ..crate::carry::ResultLine::default()
            }),
            end: ShellEnd::Exit(1),
        };

        let (_, recordings) = carry_one_step(
            &dir,
            "kind = \"agent\"\nharness = \"claude-code\"",
            &mut Passes,
            &mut agents,
        );

        assert_eq!(
            last_frame_text(&recordings),
            "── exit 1 · $0.30 · 2s · 2 turns\n"
        );
    }

    /// An agent run that starts, hits the usage limit, then exits 0.
    struct HitsLimit;

    impl crate::carry::AgentRuns for HitsLimit {
        fn run(
            &mut self,
            _run: crate::carry::AgentRun,
            on: &mut dyn FnMut(crate::carry::AgentSignal),
        ) -> crate::carry::AgentDone {
            on(crate::carry::AgentSignal::Spawned);
            on(crate::carry::AgentSignal::Stream(
                pb_harness::claude_code::Signal::LimitReached {
                    resets_at: jiff::Timestamp::UNIX_EPOCH,
                },
            ));
            crate::carry::AgentDone {
                end: ShellEnd::Exit(0),
            }
        }
    }

    #[test]
    fn qa_a_limit_reached_runs_done_frame_is_written_before_its_ask() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");

        let (done_at_ask, _) = carry_one_step(
            &dir,
            "kind = \"agent\"\nharness = \"claude-code\"",
            &mut Passes,
            &mut HitsLimit,
        );

        assert_eq!(done_at_ask, [true]);
    }

    fn qa_result() -> crate::carry::ResultLine {
        crate::carry::ResultLine {
            duration_ms: Some(2_000),
            cost_usd: Some(0.3),
            turns: Some(2),
            ..crate::carry::ResultLine::default()
        }
    }

    #[test]
    fn qa_an_agent_killed_after_its_result_reads_as_its_signal() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let mut agents = Agent {
            result: Some(qa_result()),
            end: ShellEnd::Signal(9),
        };

        let (done_at_ask, recordings) = carry_one_step(
            &dir,
            "kind = \"agent\"\nharness = \"claude-code\"",
            &mut Passes,
            &mut agents,
        );

        assert_eq!(done_at_ask, [true]);
        assert_eq!(
            last_frame_text(&recordings),
            "── signal 9 · $0.30 · 2s · 2 turns\n"
        );
    }

    #[test]
    fn qa_an_agent_that_says_result_and_exits_zero_reads_done() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let mut agents = Agent {
            result: Some(qa_result()),
            end: ShellEnd::Exit(0),
        };

        let (_, recordings) = carry_one_step(
            &dir,
            "kind = \"agent\"\nharness = \"claude-code\"",
            &mut Passes,
            &mut agents,
        );

        assert_eq!(
            last_frame_text(&recordings),
            "── done · $0.30 · 2s · 2 turns\n"
        );
    }

    /// Every step fails to start.
    struct NeverStarts;

    impl ShellRuns for NeverStarts {
        fn run(&mut self, _run: ShellRun<'_>) -> ShellDone {
            ShellDone {
                end: ShellEnd::NotStarted("no such shell".to_owned()),
                tail: Vec::new(),
            }
        }
    }

    #[test]
    fn a_shell_step_that_never_started_reads_didnt_start() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let mut agents = Agent {
            result: None,
            end: ShellEnd::Exit(0),
        };

        let (_, recordings) = carry_one_step(
            &dir,
            "kind = \"shell\"\ncommand = \"true\"",
            &mut NeverStarts,
            &mut agents,
        );

        assert_eq!(last_frame_text(&recordings), "── didn't start\n");
    }

    /// Every step starts, and how it ended can't be read.
    struct EndUnread;

    impl ShellRuns for EndUnread {
        fn run(&mut self, _run: ShellRun<'_>) -> ShellDone {
            ShellDone {
                end: ShellEnd::Unread("couldn't wait for it".to_owned()),
                tail: Vec::new(),
            }
        }
    }

    #[test]
    fn a_shell_step_whose_end_couldnt_be_read_reads_error() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let mut agents = Agent {
            result: None,
            end: ShellEnd::Exit(0),
        };

        let (done_at_ask, recordings) = carry_one_step(
            &dir,
            "kind = \"shell\"\ncommand = \"true\"",
            &mut EndUnread,
            &mut agents,
        );

        assert_eq!(done_at_ask, [true]);
        let text = last_frame_text(&recordings);
        assert!(text.starts_with("── error · "), "{text}");
    }

    #[test]
    fn qa_a_shell_step_that_never_started_warns_in_its_recording_then_ends_it() {
        use base64::Engine;
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().canonicalize().expect("canonical");
        let mut agents = Agent {
            result: None,
            end: ShellEnd::Exit(0),
        };

        let (done_at_ask, recordings) = carry_one_step(
            &dir,
            "kind = \"shell\"\ncommand = \"true\"",
            &mut NeverStarts,
            &mut agents,
        );

        assert_eq!(done_at_ask, [true]);
        let entry = fs::read_dir(&recordings)
            .expect("recordings")
            .next()
            .expect("a recording")
            .expect("entry");
        let text = fs::read_to_string(entry.path()).expect("recording");
        let frames: Vec<pb_proto::Frame> = text
            .lines()
            .map(|line| {
                serde_json::from_str::<pb_proto::RecordingLine>(line)
                    .expect("a line")
                    .frame
            })
            .collect();
        let seqs: Vec<u64> = frames.iter().map(|frame| frame.seq).collect();
        assert_eq!(seqs, (1..=frames.len() as u64).collect::<Vec<_>>());
        let warned = frames.iter().position(|frame| {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&frame.bytes_b64)
                .expect("base64");
            matches!(frame.kind, Some(pb_proto::FrameKind::Warning))
                && String::from_utf8_lossy(&bytes).contains("no such shell")
        });
        assert!(warned.is_some(), "{text}");
        assert!(matches!(
            frames.last().and_then(|frame| frame.kind.clone()),
            Some(pb_proto::FrameKind::Done(_))
        ));
    }

    /// Every step exits 1.
    struct Fails;

    impl ShellRuns for Fails {
        fn run(&mut self, _run: ShellRun<'_>) -> ShellDone {
            ShellDone {
                end: ShellEnd::Exit(1),
                tail: Vec::new(),
            }
        }
    }
}
