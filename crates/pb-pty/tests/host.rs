//! `PtyHost` against real PTYs: `/bin/sh`, `stty`, `cat`, `sleep`; no network.

use std::time::{Duration, Instant};

use pb_pty::{
    Error, ExitReport, HostSettings, Output, PtyHost, Subscription, TerminalHost, TerminalId,
    TerminalSize, TerminalSpec,
};

const WAIT: Duration = Duration::from_secs(5);

fn id(n: u128) -> TerminalId {
    TerminalId::from_uuid(uuid::Uuid::from_u128(n))
}

fn sh(script: &str) -> TerminalSpec {
    TerminalSpec {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        workdir: std::env::temp_dir(),
        env: vec![],
        exact_env: false,
        size: TerminalSize {
            rows: 24,
            columns: 80,
        },
    }
}

fn host() -> PtyHost {
    PtyHost::new(HostSettings {
        grace: Duration::from_millis(200),
        ..HostSettings::default()
    })
}

async fn next(sub: &mut Subscription) -> Option<Output> {
    match tokio::time::timeout(WAIT, sub.next()).await {
        Ok(item) => item,
        Err(_) => panic!("timed out waiting for output"),
    }
}

/// Everything up to and including the exit report.
async fn collect(sub: &mut Subscription) -> (Vec<u8>, ExitReport) {
    let mut bytes = Vec::new();
    loop {
        match next(sub).await {
            Some(Output::Bytes(b)) => bytes.extend(b),
            Some(Output::Exited(report)) => return (bytes, report),
            Some(_) => {}
            None => panic!("subscription ended without an exit report"),
        }
    }
}

/// Reads until `needle` shows up in the output.
async fn read_until(sub: &mut Subscription, needle: &str) -> String {
    let mut text = String::new();
    while !text.contains(needle) {
        match next(sub).await {
            Some(Output::Bytes(b)) => text.push_str(&String::from_utf8_lossy(&b)),
            other => panic!("expected {needle:?}, got {other:?} after {text:?}"),
        }
    }
    text
}

#[tokio::test]
async fn a_terminal_with_an_exact_environment_sees_only_its_spec() {
    // SAFETY: the variable is unique to this test and nothing else reads it.
    unsafe { std::env::set_var("PB_PTY_TEST_DAEMON_ONLY", "leaked") };
    let host = host();
    let mut spec = sh("/usr/bin/env");
    spec.env = vec![("PB_PTY_TEST_SPEC".into(), "given".into())];
    spec.exact_env = true;
    let mut sub = host.spawn(id(90), spec).unwrap();

    let (bytes, _) = collect(&mut sub).await;

    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("PB_PTY_TEST_SPEC=given"), "{text}");
    assert!(text.contains("TERM=xterm-256color"), "{text}");
    assert!(text.contains("COLORTERM=truecolor"), "{text}");
    assert!(!text.contains("PB_PTY_TEST_DAEMON_ONLY"), "{text}");
}

#[tokio::test]
async fn a_spawned_terminal_streams_its_output_to_a_subscriber() {
    let host = host();
    let mut sub = host.spawn(id(1), sh("printf hello")).unwrap();

    let (bytes, report) = collect(&mut sub).await;

    assert!(String::from_utf8_lossy(&bytes).starts_with("hello"));
    assert_eq!(report, ExitReport::Code(0));
}

#[tokio::test]
async fn two_subscribers_see_the_same_bytes() {
    let host = host();
    let mut first = host.spawn(id(1), sh("read line; printf ab")).unwrap();
    let mut second = host.subscribe(&id(1)).unwrap();
    host.write(&id(1), b"go\n").unwrap();

    let (a, _) = collect(&mut first).await;
    let (b, _) = collect(&mut second).await;

    assert_eq!(a, b);
    assert!(String::from_utf8_lossy(&a).contains("ab"));
}

#[tokio::test]
async fn written_bytes_reach_the_program_as_input() {
    let host = host();
    let mut spec = sh("");
    spec.program = "cat".into();
    spec.args = vec![];
    let mut sub = host.spawn(id(1), spec).unwrap();

    host.write(&id(1), b"ping\n").unwrap();

    read_until(&mut sub, "ping").await;
    host.kill(&id(1)).unwrap();
}

#[tokio::test]
async fn resize_changes_the_size_the_program_sees() {
    let host = host();
    let mut sub = host.spawn(id(1), sh("read line; stty size")).unwrap();

    host.resize(
        &id(1),
        TerminalSize {
            rows: 40,
            columns: 120,
        },
    )
    .unwrap();
    host.write(&id(1), b"go\n").unwrap();

    read_until(&mut sub, "40 120").await;
}

#[tokio::test]
async fn a_program_that_exits_reports_its_exit_code() {
    let host = host();
    let mut sub = host.spawn(id(1), sh("exit 3")).unwrap();

    let (_, report) = collect(&mut sub).await;

    assert_eq!(report, ExitReport::Code(3));
}

#[tokio::test]
async fn kill_ends_the_terminal_and_its_children() {
    let host = host();
    let mut sub = host
        .spawn(id(1), sh("sleep 60 & echo child=$!; wait"))
        .unwrap();
    let text = read_until(&mut sub, "child=").await;
    let tail = text.split("child=").nth(1).unwrap_or("");
    let pid_text: String = tail.chars().take_while(char::is_ascii_digit).collect();
    let pid: i32 = pid_text.parse().expect("child pid");

    host.kill(&id(1)).unwrap();

    collect(&mut sub).await;
    let deadline = Instant::now() + WAIT;
    let gone = loop {
        let alive = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None);
        if alive == Err(nix::errno::Errno::ESRCH) {
            break true;
        }
        if Instant::now() > deadline {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(gone, "child {pid} still runs");
}

#[tokio::test]
async fn a_program_that_ignores_hangup_is_killed_after_the_grace_period() {
    let host = host();
    let mut sub = host
        .spawn(id(1), sh(r#"trap "" HUP; echo ready; sleep 60"#))
        .unwrap();
    read_until(&mut sub, "ready").await;

    let started = Instant::now();
    host.kill(&id(1)).unwrap();
    let (_, report) = collect(&mut sub).await;

    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(report, ExitReport::Signal("KILL".into()));
}

#[tokio::test]
async fn an_ended_terminal_refuses_write_and_resize() {
    let host = host();
    let mut sub = host.spawn(id(1), sh("exit 0")).unwrap();
    collect(&mut sub).await;

    let write = host.write(&id(1), b"x");
    let resize = host.resize(
        &id(1),
        TerminalSize {
            rows: 10,
            columns: 10,
        },
    );
    let kill = host.kill(&id(1));

    assert!(matches!(write, Err(Error::Ended(t)) if t == id(1)));
    assert!(matches!(resize, Err(Error::Ended(t)) if t == id(1)));
    assert!(kill.is_ok());
}

#[tokio::test]
async fn spawning_a_missing_program_is_an_error() {
    let host = host();
    let mut spec = sh("");
    spec.program = "/no/such/program".into();

    let result = host.spawn(id(1), spec);

    assert!(matches!(result, Err(Error::Spawn { .. })), "{result:?}");
}

/// A host whose subscribers lag after two chunks.
fn small_channel_host() -> PtyHost {
    PtyHost::new(HostSettings {
        channel_capacity: 2,
        ..HostSettings::default()
    })
}

/// No newlines, so the PTY translates nothing and the count is exact.
const TWO_MILLION: &str = "head -c 2000000 /dev/zero | tr '\\0' a";

#[tokio::test]
async fn the_spawning_subscription_never_misses_bytes() {
    let host = small_channel_host();
    let mut sub = host.spawn(id(1), sh(TWO_MILLION)).unwrap();
    // Another subscriber, read to the end, tells us the program is done; we haven't read.
    let mut watcher = host.subscribe(&id(1)).unwrap();
    while next(&mut watcher).await.is_some() {}

    let mut received = 0;
    let mut exits = 0;
    while let Some(item) = next(&mut sub).await {
        match item {
            Output::Bytes(bytes) => received += bytes.len() as u64,
            Output::Missed { bytes } => panic!("the spawning subscription missed {bytes} bytes"),
            Output::Exited(_) => exits += 1,
            _ => {}
        }
    }

    assert_eq!(received, 2_000_000);
    assert_eq!(exits, 1);
}

#[tokio::test]
async fn a_later_subscriber_is_still_told_what_it_missed() {
    let host = small_channel_host();
    let mut first = host.spawn(id(1), sh(TWO_MILLION)).unwrap();
    let mut later = host.subscribe(&id(1)).unwrap();
    while next(&mut first).await.is_some() {}

    let mut missed = 0;
    let mut received = 0;
    let mut exits = 0;
    while let Some(item) = next(&mut later).await {
        match item {
            Output::Bytes(bytes) => received += bytes.len() as u64,
            Output::Missed { bytes } => missed += bytes,
            Output::Exited(_) => exits += 1,
            _ => {}
        }
    }

    assert!(missed > 0);
    assert!(received + missed <= 2_000_000, "{received} + {missed}");
    assert_eq!(exits, 1);
}

/// `sh -c "<descendant> & wait"`, where the descendant perl calls setsid, runs `perl_setup`
/// and prints its pid.
fn with_descendant_outside_the_group(perl_setup: &str) -> TerminalSpec {
    // The pid is printed after setsid, so the descendant is out of the group before the kill.
    sh(&format!(
        r#"perl -MPOSIX -e '$|=1; setsid(); {perl_setup} print "pid=$$\n"; sleep 60' & wait"#
    ))
}

/// The pid the descendant printed.
async fn descendant_pid(sub: &mut Subscription) -> Option<nix::unistd::Pid> {
    let text = read_until(sub, "pid=").await;
    let tail = text.split("pid=").nth(1)?;
    let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
    Some(nix::unistd::Pid::from_raw(digits.parse().ok()?))
}

/// Whether `pid` is gone (or a zombie awaiting init's reaping) before `deadline`.
async fn gone_by(pid: nix::unistd::Pid, deadline: Instant) -> bool {
    loop {
        if nix::sys::signal::kill(pid, None) == Err(nix::errno::Errno::ESRCH) || is_zombie(pid) {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn kill_reaches_a_descendant_that_left_the_process_group() {
    let host = host();
    let mut sub = host
        .spawn(id(1), with_descendant_outside_the_group(""))
        .unwrap();
    let pid = descendant_pid(&mut sub).await.expect("descendant pid");

    host.kill(&id(1)).unwrap();

    // Grace (200 ms) plus a second.
    let gone = gone_by(pid, Instant::now() + Duration::from_millis(1200)).await;
    let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL);
    assert!(gone, "descendant {pid} still runs");
}

#[tokio::test]
async fn kill_ends_a_descendant_outside_the_group_that_ignores_hangup_after_the_program_ended() {
    let host = host();
    // The shell dies on the hangup at once; the descendant ignores it, so only the SIGKILL
    // at the end of the grace period, after the program has ended, can stop it.
    let mut sub = host
        .spawn(
            id(1),
            with_descendant_outside_the_group(r#"$SIG{HUP}="IGNORE";"#),
        )
        .unwrap();
    let pid = descendant_pid(&mut sub).await.expect("descendant pid");

    host.kill(&id(1)).unwrap();

    let gone = gone_by(pid, Instant::now() + Duration::from_millis(1200)).await;
    let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL);
    assert!(gone, "descendant {pid} still runs");
}

fn is_zombie(pid: nix::unistd::Pid) -> bool {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).trim().starts_with('Z'))
}

#[tokio::test]
async fn kill_still_ends_a_plain_program_within_the_grace_period() {
    let host = host();
    let mut sub = host
        .spawn(id(1), sh(r#"trap "" HUP; echo ready; sleep 60"#))
        .unwrap();
    read_until(&mut sub, "ready").await;

    let started = Instant::now();
    host.kill(&id(1)).unwrap();
    let (_, report) = collect(&mut sub).await;

    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(report, ExitReport::Signal("KILL".into()));
}

#[tokio::test]
async fn the_exit_report_comes_while_a_descendant_that_left_the_group_holds_the_terminal() {
    let host = host();
    // perl's setsid takes the descendant out of the program's group, so kill and the
    // after-exit SIGKILL miss it; it keeps the terminal open for a minute.
    let mut sub = host
        .spawn(
            id(1),
            sh(r#"perl -MPOSIX -e '$|=1; setsid(); print "orphan=$$\n"; sleep 60' & sleep 0.3; exit 0"#),
        )
        .unwrap();

    let (bytes, report) = collect(&mut sub).await;

    assert_eq!(report, ExitReport::Code(0));
    let text = String::from_utf8_lossy(&bytes);
    let pid: String = text
        .split("orphan=")
        .nth(1)
        .unwrap_or("")
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if let Ok(pid) = pid.parse::<i32>() {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}
