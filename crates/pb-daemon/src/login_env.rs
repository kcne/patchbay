//! The environment of the user's login shell, which shell steps run in: a
//! daemon started by launchd or from an app has none of what `.zshrc` sets
//! (nvm, pnpm, PATH additions). Captured once per process.

use std::cell::OnceCell;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, killpg};
use nix::unistd::{Pid, setsid};
use thiserror::Error;
use tracing::warn;

use crate::stop::Ending;

/// Printed around `env -0`, so a shell's banners and prompts don't mix into it.
const START: &str = "\u{1e}PATCHBAY_ENV_START\u{1e}";
const END: &str = "\u{1e}PATCHBAY_ENV_END\u{1e}";

/// How long a login shell gets to print its environment.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(10);

/// How often a read looks whether its patch was asked to end.
const TICK: Duration = Duration::from_millis(50);

/// The environment steps and agents get, read at the first one, once for the
/// process: shell and agent runners share one.
pub(crate) struct StepEnvironment {
    login_env: OnceCell<Vec<(OsString, OsString)>>,
    /// The patch whose ending kills the login shell while it is read.
    ending: Ending,
}

impl StepEnvironment {
    pub(crate) fn new(ending: &Ending) -> Self {
        Self {
            login_env: OnceCell::new(),
            ending: ending.clone(),
        }
    }

    /// The login shell's environment, else this process's own; the daemon's
    /// `PATCHBAY_*` variables win.
    pub(crate) fn get(&self) -> &[(OsString, OsString)] {
        self.login_env.get_or_init(|| {
            let env = match read_login_environment(&self.ending) {
                Ok(env) => env,
                // The step it was for is ended as it spawns.
                Err(LoginEnvError::Ended) => env::vars_os().collect(),
                Err(error) => {
                    warn!("{error}; steps get patchbayd's own environment");
                    env::vars_os().collect()
                }
            };
            let daemon_env: Vec<_> = env::vars_os().collect();
            let mut env = without_claude_code_session(env);
            env.extend(
                daemon_env
                    .into_iter()
                    .filter(|(name, _)| name.as_bytes().starts_with(b"PATCHBAY_")),
            );
            env
        })
    }

    /// An environment given, not read.
    #[cfg(test)]
    pub(crate) fn fixed(env: Vec<(OsString, OsString)>) -> Self {
        Self {
            login_env: OnceCell::from(env),
            ending: Ending::new(),
        }
    }
}

/// The variables Claude Code sets for the programs it runs, which mark its
/// session rather than configure it. A daemon started inside a Claude Code
/// session must not hand that session to a step's agent. Settings such as
/// `CLAUDE_CODE_USE_BEDROCK` are the person's configuration and stay, even
/// when the daemon has them with the same value (a profile sets both).
const CLAUDE_CODE_SESSION_MARKERS: [&str; 3] = [
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SSE_PORT",
];

/// `env` without Claude Code's session markers.
fn without_claude_code_session(env: Vec<(OsString, OsString)>) -> Vec<(OsString, OsString)> {
    env.into_iter()
        .filter(|(name, _)| {
            !CLAUDE_CODE_SESSION_MARKERS
                .iter()
                .any(|marker| name.as_bytes() == marker.as_bytes())
        })
        .collect()
}

fn read_login_environment(ending: &Ending) -> Result<Vec<(OsString, OsString)>, LoginEnvError> {
    // `/bin/sh` is on every Unix; a Linux daemon may have no zsh. A `SHELL`
    // that names a missing shell stays an error: the warning says so.
    let shell = env::var_os("SHELL").unwrap_or_else(|| OsString::from("/bin/sh"));
    login_environment(&shell, TIMEOUT, ending)
}

/// Why the login shell's environment couldn't be read.
#[derive(Debug, Error)]
pub(crate) enum LoginEnvError {
    #[error("couldn't run the login shell: {0}")]
    Spawn(std::io::Error),
    #[error("the login shell didn't print its environment in {} s", .0.as_secs())]
    TimedOut(Duration),
    #[error("the login shell printed no environment")]
    NothingPrinted,
    #[error("the patch was asked to end while its login shell was read")]
    Ended,
}

/// The login shell's environment: `shell -l -i -c 'env -0'`, with stdin null
/// (`-i` must not wait on a terminal). Never logged: it holds secrets.
pub(crate) fn login_environment(
    shell: &OsStr,
    timeout: Duration,
    ending: &Ending,
) -> Result<Vec<(OsString, OsString)>, LoginEnvError> {
    let script = format!("printf '%s' '{START}'; env -0; printf '%s' '{END}'");
    let mut command = Command::new(shell);
    command
        .args(["-l", "-i", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: `setsid` is async-signal-safe and touches no memory of ours.
    unsafe {
        // A session of its own, off the terminal: `-i` would otherwise take
        // the terminal's foreground group, so Ctrl-C would reach it and not
        // patchbayd. It leads its own process group, which ending kills.
        command.pre_exec(|| setsid().map(drop).map_err(io::Error::from));
    }
    let mut child = command.spawn().map_err(LoginEnvError::Spawn)?;
    ending.login_shell_started(child.id());
    let mut out = child.stdout.take().ok_or(LoginEnvError::NothingPrinted)?;
    let (sent, printed) = mpsc::channel();
    thread::spawn(move || {
        let _ = sent.send(read_until_end(&mut out));
    });
    let printed = wait_for(&printed, timeout, ending);
    if printed.is_ok() {
        // The shell is done; jobs its startup files left running are the user's.
        let _ = child.kill();
    } else {
        // Overdue or ended: its group goes too, so a job its startup files
        // run, such as a `sleep`, doesn't outlive it.
        if let Ok(group) = i32::try_from(child.id()) {
            let _ = killpg(Pid::from_raw(group), Signal::SIGKILL);
        }
    }
    // Before the reap: until then its pid can't belong to another process.
    ending.login_shell_ended();
    let _ = child.wait();
    parse(&printed?).ok_or(LoginEnvError::NothingPrinted)
}

/// The shell's output, unless `timeout` passes or the patch is asked to end
/// first: a shell's children can hold its pipe open after it is killed.
fn wait_for(
    printed: &mpsc::Receiver<Vec<u8>>,
    timeout: Duration,
    ending: &Ending,
) -> Result<Vec<u8>, LoginEnvError> {
    let began = Instant::now();
    loop {
        let left = timeout.saturating_sub(began.elapsed());
        match printed.recv_timeout(left.min(TICK)) {
            Ok(bytes) => return Ok(bytes),
            Err(RecvTimeoutError::Timeout) if ending.asked() => return Err(LoginEnvError::Ended),
            Err(RecvTimeoutError::Timeout) if left > TICK => {}
            Err(_) => return Err(LoginEnvError::TimedOut(timeout)),
        }
    }
}

/// Reads until the END marker or EOF. Not to EOF alone: a background job the
/// shell's startup files left running keeps the pipe open after the shell exits.
fn read_until_end(out: &mut impl Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        match out.read(&mut chunk) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => return bytes,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
        }
        if parse(&bytes).is_some() {
            return bytes;
        }
    }
}

/// The `NAME=value` entries between the markers; None if either is missing.
fn parse(bytes: &[u8]) -> Option<Vec<(OsString, OsString)>> {
    let after = find(bytes, START.as_bytes())? + START.len();
    let end = after + find(&bytes[after..], END.as_bytes())?;
    let entries = bytes[after..end]
        .split(|&b| b == 0)
        .filter_map(|entry| {
            let equals = entry.iter().position(|&b| b == b'=')?;
            let name = OsStr::from_bytes(&entry[..equals]).to_os_string();
            let value = OsString::from_vec(entry[equals + 1..].to_vec());
            Some((name, value))
        })
        .collect();
    Some(entries)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed(entries: &[u8]) -> Vec<u8> {
        [
            b"banner\n",
            START.as_bytes(),
            entries,
            END.as_bytes(),
            b"bye",
        ]
        .concat()
    }

    fn pair(name: &str, value: &str) -> (OsString, OsString) {
        (OsString::from(name), OsString::from(value))
    }

    #[test]
    fn a_claude_code_variable_the_daemon_has_never_reaches_a_step() {
        // The daemon was started inside Claude Code; the login shell inherits.
        let login = vec![
            pair("PATH", "/bin"),
            pair("CLAUDECODE", "1"),
            pair("CLAUDE_CODE_ENTRYPOINT", "cli"),
            pair("CLAUDE_CODE_SSE_PORT", "51234"),
        ];

        let env = without_claude_code_session(login);

        assert_eq!(env, vec![pair("PATH", "/bin")]);
    }

    #[test]
    fn a_claude_code_setting_the_daemon_shares_stays() {
        // A profile's setting reaches the daemon too, with the same value:
        // it is the person's configuration, not a session to drop.
        let login = vec![
            pair("CLAUDE_CODE_USE_BEDROCK", "1"),
            pair("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "8000"),
        ];

        let env = without_claude_code_session(login.clone());

        assert_eq!(env, login);
    }

    #[test]
    fn entries_are_read_between_the_markers() {
        let bytes = printed(b"A=1\0PATH=/a:/b\0");

        let env = parse(&bytes).unwrap_or_default();

        assert_eq!(
            env,
            vec![
                (OsString::from("A"), OsString::from("1")),
                (OsString::from("PATH"), OsString::from("/a:/b")),
            ]
        );
    }

    #[test]
    fn a_value_may_hold_equals_signs_and_newlines() {
        let bytes = printed(b"X=a=b\nc\0");

        let env = parse(&bytes).unwrap_or_default();

        assert_eq!(env, vec![(OsString::from("X"), OsString::from("a=b\nc"))]);
    }

    #[test]
    fn output_without_markers_is_nothing() {
        assert_eq!(parse(b"A=1\0"), None);
        assert_eq!(parse(START.as_bytes()), None);
    }

    #[test]
    fn a_shell_that_prints_nothing_is_an_error() {
        let env = login_environment(
            OsStr::new("/usr/bin/true"),
            Duration::from_secs(5),
            &Ending::new(),
        );

        assert!(matches!(env, Err(LoginEnvError::NothingPrinted)));
    }

    /// A fake login shell running `body`, then the `-c` script it was given.
    fn shell(dir: &tempfile::TempDir, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.path().join("shell");
        let script =
            format!("#!/bin/sh\nfor last; do :; done\n{body}\nexec /bin/sh -c \"$last\"\n");
        let written = std::fs::write(&path, script)
            .and_then(|()| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)));
        assert!(written.is_ok(), "{written:?}");
        path
    }

    #[test]
    fn a_shell_that_hangs_times_out() {
        let Ok(dir) = tempfile::TempDir::new() else {
            panic!("temp dir")
        };
        let shell = shell(&dir, "sleep 30");

        let env = login_environment(
            shell.as_os_str(),
            Duration::from_millis(300),
            &Ending::new(),
        );

        assert!(
            matches!(env, Err(LoginEnvError::TimedOut(t)) if t == Duration::from_millis(300)),
            "{env:?}"
        );
    }

    #[test]
    fn a_timeout_shorter_than_a_tick_still_times_out_on_time() {
        let Ok(dir) = tempfile::TempDir::new() else {
            panic!("temp dir")
        };
        let shell = shell(&dir, "sleep 30");
        let began = std::time::Instant::now();

        let env = login_environment(shell.as_os_str(), Duration::from_millis(10), &Ending::new());

        assert!(
            began.elapsed() < Duration::from_secs(3),
            "{:?}",
            began.elapsed()
        );
        assert!(
            matches!(env, Err(LoginEnvError::TimedOut(t)) if t == Duration::from_millis(10)),
            "{env:?}"
        );
    }

    #[test]
    fn a_patch_asked_before_the_read_still_gets_an_environment_printed_at_once() {
        let Ok(dir) = tempfile::TempDir::new() else {
            panic!("temp dir")
        };
        let shell = shell(&dir, "");
        let ending = Ending::new();
        ending.end();
        let began = std::time::Instant::now();

        let env = login_environment(shell.as_os_str(), Duration::from_secs(10), &ending);

        assert!(
            began.elapsed() < Duration::from_secs(3),
            "{:?}",
            began.elapsed()
        );
        // Either is right; neither waits for the timeout.
        assert!(matches!(env, Ok(_) | Err(LoginEnvError::Ended)), "{env:?}");
    }

    #[test]
    fn ending_the_patch_cuts_the_login_shell_short() {
        let Ok(dir) = tempfile::TempDir::new() else {
            panic!("temp dir")
        };
        let started = dir.path().join("started");
        let shell = shell(&dir, &format!("touch {}\nsleep 30", started.display()));
        let ending = Ending::new();
        let reading = {
            let ending = ending.clone();
            std::thread::spawn(move || {
                login_environment(shell.as_os_str(), Duration::from_secs(10), &ending)
            })
        };
        while !started.exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let began = std::time::Instant::now();

        ending.end();

        let env = reading.join().expect("thread");
        assert!(
            began.elapsed() < Duration::from_secs(3),
            "{:?}",
            began.elapsed()
        );
        assert!(matches!(env, Err(LoginEnvError::Ended)), "{env:?}");
    }

    /// An interactive shell takes the terminal's foreground group, so Ctrl-C
    /// would reach it instead of patchbayd: it gets a group of its own.
    #[test]
    fn the_login_shell_is_read_in_a_process_group_of_its_own() {
        let Ok(dir) = tempfile::TempDir::new() else {
            panic!("temp dir")
        };
        let (pid, group) = (dir.path().join("pid"), dir.path().join("group"));
        let shell = shell(
            &dir,
            &format!(
                "echo $$ > {}\nps -o pgid= -p $$ > {}",
                pid.display(),
                group.display()
            ),
        );

        let env = login_environment(shell.as_os_str(), Duration::from_secs(10), &Ending::new());

        assert!(env.is_ok(), "{env:?}");
        let read = |path: &std::path::Path| {
            std::fs::read_to_string(path)
                .expect("written")
                .trim()
                .to_owned()
        };
        assert_eq!(read(&group), read(&pid));
    }

    #[test]
    fn ending_the_patch_ends_the_login_shells_jobs() {
        let Ok(dir) = tempfile::TempDir::new() else {
            panic!("temp dir")
        };
        let (job, started) = (dir.path().join("job"), dir.path().join("started"));
        let shell = shell(
            &dir,
            &format!(
                "sleep 30 &\necho $! > {}\ntouch {}\nwait",
                job.display(),
                started.display()
            ),
        );
        let ending = Ending::new();
        let reading = {
            let ending = ending.clone();
            std::thread::spawn(move || {
                login_environment(shell.as_os_str(), Duration::from_secs(10), &ending)
            })
        };
        while !started.exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let job = std::fs::read_to_string(&job)
            .expect("job")
            .trim()
            .to_owned();

        ending.end();

        let env = reading.join().expect("thread");
        assert!(matches!(env, Err(LoginEnvError::Ended)), "{env:?}");
        let alive = || {
            std::process::Command::new("kill")
                .args(["-0", &job])
                .stderr(std::process::Stdio::null())
                .status()
                .expect("kill")
                .success()
        };
        let began = std::time::Instant::now();
        while alive() && began.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(), "the login shell's job {job} still runs");
    }

    #[test]
    fn a_shell_leaving_a_background_job_gives_its_environment_at_once() {
        let Ok(dir) = tempfile::TempDir::new() else {
            panic!("temp dir")
        };
        let shell = shell(&dir, "sleep 30 &\nexport PB_LOGIN_MARKER=yes");
        let began = std::time::Instant::now();

        let env = login_environment(shell.as_os_str(), Duration::from_secs(60), &Ending::new());

        // Well under the job's 30 s and the 60 s timeout, with room for macOS
        // checking the new script on its first run, which queues under load (#278).
        assert!(
            began.elapsed() < Duration::from_secs(15),
            "{:?}",
            began.elapsed()
        );
        let env = env.unwrap_or_default();
        assert!(
            env.contains(&(OsString::from("PB_LOGIN_MARKER"), OsString::from("yes"))),
            "{env:?}"
        );
    }
}
