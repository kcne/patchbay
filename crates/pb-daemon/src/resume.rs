//! `patchbayd resume <patch-id>`: folds the patch's log and carries it on in
//! the foreground, answering its asks with lines typed on stdin as `start`
//! does. Ctrl-C and a killed daemon end the same way, with the patch open;
//! this is how it goes on (D11: startup and recovery are the same). A turn
//! that was cut off carries on in its session without asking.
//!
//! A step the killed daemon started may still run: its process isn't found
//! again until `TerminalHost` owns the processes, so a Continue can run beside it.

use std::env;
use std::process::ExitCode;

use clap::Args;
use pb_core::PatchId;
use uuid::Uuid;

use crate::answering::carry_answering;
use crate::carry::{CarriedPatch, World};
use crate::foreground::{RandomIds, RepoRestorePoints, StdinAnswers, SystemClock, TerminalLines};
use crate::headless::ForegroundClaude;
use crate::log::{LogError, PatchLog, data_dir};
use crate::login_env::StepEnvironment;
use crate::recording::Recordings;
use crate::shell::ForegroundShell;
use crate::skills::user_home;
use crate::stop::Ending;
use pb_git::GitCli;
use pb_harness::claude_code::claude_program;

/// What `patchbayd resume` takes.
#[derive(Args)]
pub(crate) struct ResumeArgs {
    /// The patch's id, as `start` printed it.
    patch: String,
}

/// Why `resume` ended before it carried the patch.
enum ResumeError {
    /// The patch id is wrong or names no patch. Exit 2.
    Invalid(String),
    /// Anything else. Exit 1.
    Other(anyhow::Error),
}

impl From<anyhow::Error> for ResumeError {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

/// Runs `resume`: exit 0 once the patch is closed or stdin ends at an ask, 2
/// for an unknown patch, 1 for any other error, including a patch another
/// patchbayd is carrying.
pub(crate) fn run(args: ResumeArgs, ending: &Ending) -> ExitCode {
    match resume(&args, ending) {
        Ok(()) => ExitCode::SUCCESS,
        Err(ResumeError::Invalid(message)) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
        Err(ResumeError::Other(error)) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn resume(args: &ResumeArgs, ending: &Ending) -> Result<(), ResumeError> {
    let uuid = Uuid::parse_str(&args.patch)
        .map_err(|_| ResumeError::Invalid(format!("{}: not a patch id", args.patch)))?;
    let patch = PatchId::from_uuid(uuid);
    let data = data_dir()?;
    let mut log = PatchLog::open_locked(&data, patch).map_err(|error| match error {
        LogError::NoSuchPatch { .. } => ResumeError::Invalid(error.to_string()),
        other => ResumeError::Other(other.into()),
    })?;
    let git = GitCli;
    let clock = SystemClock;
    let mut ids = RandomIds;
    let restore_points = RepoRestorePoints::of_patch(&data, patch);
    let mut carried = CarriedPatch::fold(&log)?;
    let environment = StepEnvironment::new(ending);
    let named = || claude_program(env::var_os("PATCHBAY_CLAUDE").as_deref());
    // A `claude` that isn't there fails the run's want when it is needed (D38);
    // a patch with no agent steps doesn't look for it.
    let program = if carried.runs_claude() {
        ForegroundClaude::new(&environment, ending)
            .find()
            .unwrap_or_else(|_| named())
    } else {
        named()
    };
    let home = user_home();
    let mut world = World {
        clock: &clock,
        ids: &mut ids,
        git: &git,
        restore_points: &restore_points,
        ending,
        shells: &mut ForegroundShell::new(&environment, ending),
        agents: &mut ForegroundClaude::new(&environment, ending),
        claude: &program,
        events: &mut TerminalLines,
        recordings: &Recordings::new(&data),
        run: None,
        live: None,
        data: &data,
        home: home.as_deref(),
    };
    let mut answers = StdinAnswers;
    carry_answering(&mut carried, &mut log, &mut world, &mut answers)?;
    Ok(())
}
