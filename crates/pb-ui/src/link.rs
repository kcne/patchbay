//! The daemon link: one thread owns a `pb-client` connection and tells the store what it hears.
//! Typing and resizing go out on a thread and a connection of their own, so they never wait
//! for an event or for a slow call.

use base64::Engine as _;
use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use pb_client::{CallError, Client, ConnectError};
use pb_proto::{
    AskAnswer, DiffView, Empty, ErrorData, Event, EventBody, Handoff, Method, PatchDiff, PatchId,
    PatchList, PatchStarted, TerminalId, TerminalInput, TerminalOpenedResult, TerminalResize,
    Topic, WorkflowList, code,
};

use crate::review::ReviewCall;
use crate::session::TerminalCall;
use crate::store::{Heard, Refusal};

/// How long one wait for an event lasts before the thread looks again.
const WAIT: Duration = Duration::from_millis(250);
/// Tries start this far apart and double up to [`LONGEST`], as in the TUI.
const SHORTEST: Duration = Duration::from_millis(100);
const LONGEST: Duration = Duration::from_secs(1);

/// What the app sends down the link. `watch` carries the patches the page
/// wants to follow; each is subscribed once. `answers` carries the ask card's
/// answers; each is sent as `ask.answer` and its result comes back as
/// `Heard::Answered`. `terminals` carries the session pane's watching, typing
/// and resizing; frames come back as `Heard::Terminal`. `reviews` carries the
/// review page's reads; they come back as `Heard::Diff` and `Heard::Handoff`.
/// `commands` carries the Patch menu's and the tab bar's calls; a refusal comes
/// back, and so do the shell tab `terminal.open` opened, the workflows `workflow.list`
/// read and the patch `patch.start` made.
pub struct Calls {
    pub watch: Receiver<PatchId>,
    pub answers: Receiver<AskAnswer>,
    pub terminals: Receiver<TerminalCall>,
    pub reviews: Receiver<ReviewCall>,
    pub commands: Receiver<Method>,
}

/// Starts two threads: the link, which ends when `tell` has no listener left, and typing,
/// which ends when the app drops its end of `terminals`.
pub fn spawn(tell: Sender<Heard>, calls: Calls) {
    std::thread::Builder::new()
        .name("daemon-link".into())
        .spawn(move || run(&tell, calls, || Client::connect("patchbay-app")))
        .map(drop)
        .unwrap_or_else(|error| tracing::error!(%error, "the daemon link did not start"));
}

/// `connect` makes each of the two connections; the real one also starts the daemon.
fn run(
    tell: &Sender<Heard>,
    calls: Calls,
    connect: impl Fn() -> Result<Client, ConnectError> + Clone + Send + 'static,
) {
    let Calls {
        watch,
        answers,
        terminals,
        reviews,
        commands,
    } = calls;
    // Subscriptions belong to the link's connection, so watches come back to it.
    let (to_watch, watched) = std::sync::mpsc::channel();
    let typing = {
        let (tell, connect) = (tell.clone(), connect.clone());
        std::thread::Builder::new()
            .name("daemon-typing".into())
            .spawn(move || type_to(&tell, &terminals, &to_watch, connect))
    };
    if let Err(error) = typing {
        tracing::error!(%error, "typing will not reach the daemon, and no terminal will show");
    }
    let calls = Linked {
        watch,
        answers,
        watched,
        reviews,
        commands,
    };
    let mut wait = SHORTEST;
    let mut client = loop {
        match connect() {
            Ok(client) => break client,
            Err(error) => {
                if tell.send(Heard::Lost(error.to_string())).is_err() {
                    return;
                }
                std::thread::sleep(wait);
                wait = longer(wait);
            }
        }
    };
    // `reconnect` subscribes again by itself; only the first pass subscribes.
    let mut subscribed = false;
    let mut follow = Follow::default();
    loop {
        if !listen(&mut client, tell, &calls, &mut subscribed, &mut follow) {
            return;
        }
        // Broken: try again with backoff until the daemon answers.
        let mut wait = SHORTEST;
        let mut told = None;
        while let Err(error) = client.reconnect() {
            // Told once per reason: each `Lost` also drops the shells asked for.
            let why = error.to_string();
            if told.as_ref() != Some(&why) {
                if tell.send(Heard::Lost(why.clone())).is_err() {
                    return;
                }
                told = Some(why);
            }
            std::thread::sleep(wait);
            wait = longer(wait);
        }
    }
}

/// What the link's own connection sends: [`Calls`], with only the watches left of `terminals`.
struct Linked {
    watch: Receiver<PatchId>,
    answers: Receiver<AskAnswer>,
    watched: Receiver<TerminalId>,
    reviews: Receiver<ReviewCall>,
    commands: Receiver<Method>,
}

/// Sends what is typed and each resize, in order, as soon as it comes; hands watches to the link.
/// It connects on the first call, and again after a break.
fn type_to(
    tell: &Sender<Heard>,
    terminals: &Receiver<TerminalCall>,
    to_watch: &Sender<TerminalId>,
    connect: impl Fn() -> Result<Client, ConnectError>,
) {
    let mut connection: Option<Client> = None;
    while let Ok(call) = terminals.recv() {
        let (terminal, method) = match call {
            TerminalCall::Watch(terminal) => {
                // Fails only when the link has ended.
                let _ = to_watch.send(terminal);
                continue;
            }
            TerminalCall::Input { terminal, bytes } => {
                let bytes = base64::engine::general_purpose::STANDARD.encode(bytes);
                let call = Method::TerminalInput(TerminalInput::new(terminal, bytes));
                (terminal, call)
            }
            TerminalCall::Resize {
                terminal,
                rows,
                columns,
            } => {
                let call = Method::TerminalResize(TerminalResize::new(terminal, rows, columns));
                (terminal, call)
            }
        };
        // A daemon that left since the last call is found before this one is lost to it.
        if let Some(client) = &mut connection
            && client.next_event(Duration::ZERO).is_err()
        {
            connection = None;
        }
        let client = match &mut connection {
            Some(client) => client,
            None => connection.insert(connected(&connect)),
        };
        // The link tells the store about a lost daemon; here the next call connects again.
        if let Some(error) = refused(client.call::<Empty>(method).err(), terminal, tell) {
            tracing::warn!(%error, "a terminal call was lost");
            connection = None;
        }
    }
}

/// A connection, tried with backoff until the daemon answers.
fn connected(connect: &impl Fn() -> Result<Client, ConnectError>) -> Client {
    let mut wait = SHORTEST;
    loop {
        match connect() {
            Ok(client) => return client,
            Err(error) => tracing::debug!(%error, "the daemon is not back yet"),
        }
        std::thread::sleep(wait);
        wait = longer(wait);
    }
}

/// The patches the page asked to follow: `followed` the client subscribed
/// (and `reconnect` subscribes again), `pending` still to subscribe, kept
/// when a subscribe fails so the next connection tries again.
#[derive(Default)]
struct Follow {
    followed: HashSet<PatchId>,
    pending: Vec<PatchId>,
    /// The terminals subscribed, each once: the daemon replays its recording from the start.
    watched: HashSet<TerminalId>,
    /// Terminals still to subscribe, kept when a subscribe breaks so the next connection tries again.
    unwatched: Vec<TerminalId>,
}

/// Lists and subscribes, then forwards events. False when nobody listens any more;
/// true when the connection broke (after telling the store).
fn listen(
    client: &mut Client,
    tell: &Sender<Heard>,
    calls: &Linked,
    subscribed: &mut bool,
    follow: &mut Follow,
) -> bool {
    let first = client
        .call::<PatchList>(Method::PatchList)
        .map(|list| list.patches)
        .and_then(|patches| {
            if *subscribed {
                return Ok(patches);
            }
            client.subscribe(vec![Topic::Patches, Topic::Asks])?;
            *subscribed = true;
            Ok(patches)
        });
    match first {
        Ok(patches) => {
            if tell.send(Heard::Back).is_err() || tell.send(Heard::Patches(patches)).is_err() {
                return false;
            }
        }
        Err(error) => return tell.send(Heard::Lost(error.to_string())).is_ok(),
    }
    loop {
        // The daemon sends a patch's snapshot right after its subscribe.
        while let Ok(patch) = calls.watch.try_recv() {
            if !follow.followed.contains(&patch) && !follow.pending.contains(&patch) {
                follow.pending.push(patch);
            }
        }
        while let Some(&patch) = follow.pending.first() {
            if let Err(error) = client.subscribe(vec![Topic::Patch(patch)]) {
                return tell.send(Heard::Lost(error.to_string())).is_ok();
            }
            follow.pending.remove(0);
            follow.followed.insert(patch);
        }
        while let Ok(answer) = calls.answers.try_recv() {
            let ask = answer.ask;
            let result = client.call::<Empty>(Method::AskAnswer(answer));
            let broke = matches!(result, Err(CallError::Broken(_)));
            let result = result.map(drop).map_err(refusal);
            let why = result.as_ref().err().map(|refused| refused.why.clone());
            if tell.send(Heard::Answered { ask, result }).is_err() {
                return false;
            }
            if broke {
                return tell.send(Heard::Lost(why.unwrap_or_default())).is_ok();
            }
        }
        while let Ok(command) = calls.commands.try_recv() {
            let result = client.call::<serde_json::Value>(command.clone());
            let error = match result {
                Ok(result) => {
                    if let Some(heard) = answered(&command, result)
                        && tell.send(heard).is_err()
                    {
                        return false;
                    }
                    continue;
                }
                Err(error) => error,
            };
            let broke = matches!(error, CallError::Broken(_));
            let mut why = refusal(error);
            let message = why.why.clone();
            // The daemon may have read the start before the break: a second one
            // could start the patch twice.
            if broke && matches!(command, Method::PatchStart(_)) {
                why.why = format!(
                    "The connection broke, so the patch may have started. \
                     Check the patch list before you start it again: {message}"
                );
            }
            let call = Box::new(command);
            if tell.send(Heard::CommandRefused { call, why }).is_err() {
                return false;
            }
            if broke {
                return tell.send(Heard::Lost(message)).is_ok();
            }
        }
        while let Ok(call) = calls.reviews.try_recv() {
            let (heard, broke) = review_read(client, call);
            if tell.send(heard).is_err() {
                return false;
            }
            if let Some(why) = broke {
                return tell.send(Heard::Lost(why)).is_ok();
            }
        }
        while let Ok(terminal) = calls.watched.try_recv() {
            if !follow.watched.contains(&terminal) && !follow.unwatched.contains(&terminal) {
                follow.unwatched.push(terminal);
            }
        }
        // The daemon replays a terminal's recording right after its subscribe. A refusal
        // goes to the pane and leaves it unwatched, so a later watch asks again.
        while let Some(&terminal) = follow.unwatched.first() {
            let result = client.subscribe(vec![Topic::Terminal(terminal)]);
            let subscribed = result.is_ok();
            if let Some(error) = refused(result.err(), terminal, tell) {
                return tell.send(Heard::Lost(error.to_string())).is_ok();
            }
            follow.unwatched.remove(0);
            if subscribed {
                follow.watched.insert(terminal);
            }
        }
        match client.next_event(WAIT) {
            Ok(Some(Event {
                body: EventBody::Patches(patches),
                ..
            })) => {
                if tell.send(Heard::Patches(patches)).is_err() {
                    return false;
                }
            }
            Ok(Some(Event {
                body: EventBody::Asks(asks),
                ..
            })) => {
                if tell.send(Heard::Asks(asks)).is_err() {
                    return false;
                }
            }
            Ok(Some(Event {
                body: EventBody::Patch(view),
                ..
            })) => {
                if tell.send(Heard::Patch(view)).is_err() {
                    return false;
                }
            }
            Ok(Some(Event {
                topic: Topic::Terminal(terminal),
                body: EventBody::Terminal(frame),
            })) => {
                if tell.send(Heard::Terminal { terminal, frame }).is_err() {
                    return false;
                }
            }
            Ok(_) => {}
            Err(error) => return tell.send(Heard::Lost(error.to_string())).is_ok(),
        }
    }
}

/// What to tell the app about a call that worked.
fn answered(command: &Method, result: serde_json::Value) -> Option<Heard> {
    match command {
        Method::TerminalOpen(call) => {
            let opened: TerminalOpenedResult = serde_json::from_value(result).ok()?;
            Some(Heard::ShellOpened {
                patch: call.patch,
                terminal: opened.terminal,
            })
        }
        Method::WorkflowList { repo } => Some(Heard::Workflows {
            repo: repo.clone(),
            result: serde_json::from_value::<WorkflowList>(result)
                .map(|list| list.workflows)
                .map_err(|error| error.to_string()),
        }),
        // The middle pane waits for one answer or the other.
        Method::ConductorOpen => Some(
            match serde_json::from_value::<TerminalOpenedResult>(result) {
                Ok(opened) => Heard::ConductorOpened {
                    terminal: opened.terminal,
                },
                Err(error) => unreadable(command, "the Conductor may be open", &error),
            },
        ),
        Method::ConductorClose => Some(Heard::ConductorClosed),
        // The composer waits for one answer or the other.
        Method::PatchStart(_) => Some(match serde_json::from_value::<PatchStarted>(result) {
            Ok(started) => Heard::PatchStarted {
                patch: started.patch,
            },
            Err(error) => unreadable(command, "the patch may have started", &error),
        }),
        _ => None,
    }
}

/// A call that worked whose reply can't be read, told as a refusal so whoever
/// waits for it stops waiting. `maybe` says what may have happened.
fn unreadable(command: &Method, maybe: &str, error: &serde_json::Error) -> Heard {
    Heard::CommandRefused {
        call: Box::new(command.clone()),
        why: Refusal {
            why: format!("The daemon's reply can't be read, so {maybe}: {error}"),
            unfinished: false,
        },
    }
}

/// Tells the pane why the daemon refused its call; a broken connection comes back
/// to the caller instead.
fn refused(
    error: Option<CallError>,
    terminal: TerminalId,
    tell: &Sender<Heard>,
) -> Option<CallError> {
    match error? {
        CallError::Rpc(error) => {
            let _ = tell.send(Heard::Refused {
                terminal,
                code: error.code,
                why: error.message,
            });
            None
        }
        broken => Some(broken),
    }
}

/// Makes the review page's read: what to tell it, and why the connection broke if it did.
fn review_read(client: &mut Client, call: ReviewCall) -> (Heard, Option<String>) {
    let mut broke = None;
    let mut why = |error: CallError| match error {
        CallError::Rpc(error) => error.message,
        error => {
            broke = Some(error.to_string());
            error.to_string()
        }
    };
    let heard = match call {
        ReviewCall::Diff { patch, run } => {
            let call = Method::PatchDiff(PatchDiff::new(patch, run.clone()));
            let result = client.call::<DiffView>(call).map_err(&mut why);
            Heard::Diff { patch, run, result }
        }
        ReviewCall::Handoff { patch, run } => {
            let call = Method::PatchHandoff {
                patch,
                run: run.clone(),
            };
            let result = client.call::<Handoff>(call).map(|handoff| handoff.text);
            let result = result.map_err(&mut why);
            Heard::Handoff { patch, run, result }
        }
    };
    (heard, broke)
}

fn longer(wait: Duration) -> Duration {
    (wait * 2).min(LONGEST)
}

/// Why the daemon refused an answer; for unfinished work, what closing would lose.
fn refusal(error: CallError) -> Refusal {
    let CallError::Rpc(error) = error else {
        return Refusal {
            why: error.to_string(),
            unfinished: false,
        };
    };
    match error.data {
        Some(ErrorData::UnfinishedWork {
            changed,
            commits,
            tip,
            locked,
        }) if error.code == code::UNFINISHED_WORK => Refusal {
            why: lost(&changed, commits, tip.as_deref(), locked.as_deref()),
            unfinished: true,
        },
        _ => Refusal {
            why: error.message,
            unfinished: false,
        },
    }
}

/// What closing and deleting the workdir would lose, one line each.
fn lost(changed: &[String], commits: u32, tip: Option<&str>, locked: Option<&str>) -> String {
    let mut lines = vec!["Deleting the workdir would lose:".to_string()];
    if !changed.is_empty() {
        lines.push(format!("uncommitted changes: {}", changed.join(", ")));
    }
    if commits > 0 {
        let tip = tip.map_or_else(String::new, |tip| format!(" (tip {tip})"));
        lines.push(format!("{commits} commits no other branch has{tip}"));
    }
    if let Some(why) = locked {
        lines.push(format!("the workdir is locked: {why}"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::mpsc;

    use serde_json::{Value, json};

    use super::*;
    use pb_proto::TerminalOpen;

    const LONG: Duration = Duration::from_secs(5);

    /// A link with no review reads to send.
    fn calls(
        watch: Receiver<PatchId>,
        answers: Receiver<AskAnswer>,
        terminals: Receiver<TerminalCall>,
    ) -> Calls {
        Calls {
            watch,
            answers,
            terminals,
            reviews: mpsc::channel().1,
            commands: mpsc::channel().1,
        }
    }

    /// One fake daemon connection: answers each request, reports its method,
    /// and hangs up after answering `subscribe` when `hang_up` is set.
    fn serve(stream: UnixStream, seen: &mpsc::Sender<String>, hang_up: bool) {
        let Ok(mut writer) = stream.try_clone() else {
            return;
        };
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            let Ok(request) = serde_json::from_str::<Value>(&line) else {
                return;
            };
            let method = request["method"].as_str().unwrap_or_default().to_string();
            let result = match method.as_str() {
                "initialize" => {
                    json!({"daemon_version": "9.9.9", "protocol_version": pb_proto::PROTOCOL_VERSION})
                }
                "patch.list" => json!({"patches": []}),
                _ => json!({}),
            };
            let _ = seen.send(method.clone());
            let answer = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
            if writeln!(writer, "{answer}").is_err() || (hang_up && method == "subscribe") {
                return;
            }
        }
    }

    #[test]
    fn an_older_daemon_is_told_as_a_lost_link() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, _seen) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                serve_by(stream.expect("accept"), &seen_tx, |_| {
                    Some(
                        json!({"result": {"daemon_version": "9.9.9", "protocol_version": "0.1.0"}}),
                    )
                });
            }
        });
        let (tell, heard) = mpsc::channel();
        let (_follow, watch) = mpsc::channel();
        let (_answer, answers) = mpsc::channel();
        std::thread::spawn(move || {
            run(&tell, calls(watch, answers, mpsc::channel().1), move || {
                Client::connect_to(&socket, "test")
            })
        });

        let first = heard.recv_timeout(LONG).expect("the link tells the store");

        let Heard::Lost(why) = first else {
            panic!("the older daemon is used");
        };
        assert!(why.contains("patchbay daemon restart"), "{why:?}");
    }

    /// The daemon is swapped for an older one while the app runs.
    #[test]
    fn a_refused_reconnect_is_told_once() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, _seen) = mpsc::channel();
        let (refused_tx, refused) = mpsc::channel();
        std::thread::spawn(move || {
            let (first, _) = listener.accept().expect("accept 1");
            serve(first, &seen_tx, true);
            for stream in listener.incoming() {
                serve_by(stream.expect("accept"), &seen_tx, |_| {
                    Some(
                        json!({"result": {"daemon_version": "9.9.9", "protocol_version": "0.1.0"}}),
                    )
                });
                let _ = refused_tx.send(());
            }
        });
        let (tell, heard) = mpsc::channel();
        let (_follow, watch) = mpsc::channel();
        let (_answer, answers) = mpsc::channel();
        std::thread::spawn(move || {
            run(&tell, calls(watch, answers, mpsc::channel().1), move || {
                Client::connect_to(&socket, "test")
            })
        });

        // By the third refusal the link has dealt with the first two.
        for _ in 0..3 {
            refused.recv_timeout(LONG).expect("the link tries again");
        }

        let told = heard
            .try_iter()
            .filter(|item| matches!(item, Heard::Lost(why) if why.contains("daemon restart")))
            .count();
        assert_eq!(told, 1, "the refusal is told, and only when it changes");
    }

    #[test]
    fn after_a_reconnect_the_link_subscribes_once() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, seen) = mpsc::channel();
        std::thread::spawn(move || {
            let (first, _) = listener.accept().expect("accept 1");
            serve(first, &seen_tx, true);
            let _ = seen_tx.send("--- second connection ---".into());
            let (second, _) = listener.accept().expect("accept 2");
            serve(second, &seen_tx, false);
        });
        let (tell, heard) = mpsc::channel();
        let (_follow, watch) = mpsc::channel();
        let (_answer, answers) = mpsc::channel();
        std::thread::spawn(move || {
            run(&tell, calls(watch, answers, mpsc::channel().1), move || {
                Client::connect_to(&socket, "test")
            })
        });

        let mut snapshots = 0;
        while snapshots < 2 {
            if let Heard::Patches(_) = heard.recv_timeout(LONG).expect("the link tells the store") {
                snapshots += 1;
            }
        }
        drop(heard);

        let methods: Vec<String> = seen.try_iter().collect();
        let second = methods
            .iter()
            .position(|m| m.starts_with("---"))
            .expect("a second connection");
        assert_eq!(
            methods[second + 1..],
            ["initialize", "subscribe", "patch.list"],
            "all calls: {methods:?}"
        );
    }

    #[test]
    fn a_watched_patch_is_subscribed_once() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, seen) = mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            serve_lines(stream, &seen_tx, false);
        });
        let (tell, _heard) = mpsc::channel();
        let (follow, watch) = mpsc::channel();
        let (_answer, answers) = mpsc::channel();
        let id = |n: u32| -> PatchId {
            serde_json::from_value(json!(format!("00000000-0000-0000-0000-00000000000{n}")))
                .expect("a patch id")
        };
        follow.send(id(1)).expect("watch");
        follow.send(id(1)).expect("watch again");
        // The link takes watched ids in order: once it subscribes patch 2, it
        // has dealt with both asks for patch 1.
        follow.send(id(2)).expect("watch another");
        std::thread::spawn(move || {
            run(&tell, calls(watch, answers, mpsc::channel().1), move || {
                Client::connect_to(&socket, "test")
            })
        });

        let last = format!("patch:{}", id(2));
        let mut lines = Vec::new();
        while !lines.iter().any(|line: &String| line.contains(&last)) {
            lines.push(
                seen.recv_timeout(LONG)
                    .expect("the link subscribes patch 2"),
            );
        }

        let first = format!("patch:{}", id(1));
        let subscribes = lines.iter().filter(|line| line.contains(&first)).count();
        assert_eq!(subscribes, 1, "patch 1 is subscribed once: {lines:#?}");
    }

    #[test]
    fn an_answer_is_sent_as_ask_answer_and_its_result_comes_back() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, seen) = mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            serve_lines(stream, &seen_tx, false);
        });
        let (tell, heard) = mpsc::channel();
        let (_follow, watch) = mpsc::channel();
        let (answer, answers) = mpsc::channel();
        let ask: pb_proto::AskId =
            serde_json::from_value(json!("00000000-0000-0000-0000-000000000101")).expect("an id");
        answer
            .send(AskAnswer {
                ask,
                choice: Some("allow".into()),
                text: None,
                action: None,
                review: None,
                confirm: false,
            })
            .expect("send");
        std::thread::spawn(move || {
            run(&tell, calls(watch, answers, mpsc::channel().1), move || {
                Client::connect_to(&socket, "test")
            })
        });

        let result = loop {
            if let Heard::Answered { ask: id, result } = heard.recv_timeout(LONG).expect("a result")
            {
                assert_eq!(id, ask);
                break result;
            }
        };

        assert_eq!(result, Ok(()));
        let lines: Vec<String> = seen.try_iter().collect();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("ask.answer") && l.contains("allow")),
            "{lines:#?}"
        );
    }

    #[test]
    fn a_refusal_for_unfinished_work_says_what_would_be_lost() {
        let error = CallError::Rpc(pb_proto::RpcError {
            code: pb_proto::code::UNFINISHED_WORK,
            message: "unfinished work".into(),
            data: Some(pb_proto::ErrorData::UnfinishedWork {
                changed: vec!["src/lib.rs".into()],
                commits: 2,
                tip: Some("abc123".into()),
                locked: None,
            }),
        });

        let refused = refusal(error);

        assert!(refused.unfinished);
        assert!(
            refused.why.contains("uncommitted changes: src/lib.rs")
                && refused
                    .why
                    .contains("2 commits no other branch has (tip abc123)"),
            "{}",
            refused.why
        );
    }

    #[test]
    fn any_other_refusal_keeps_the_daemons_reason() {
        let error = CallError::Rpc(pb_proto::RpcError {
            code: pb_proto::code::INVALID_PARAMS,
            message: "a live run refuses a next answer".into(),
            data: None,
        });

        let refused = refusal(error);

        assert!(!refused.unfinished);
        assert_eq!(refused.why, "a live run refuses a next answer");
    }

    #[test]
    fn the_wait_doubles_up_to_the_longest() {
        let mut wait = SHORTEST;
        let mut seen = Vec::new();
        for _ in 0..5 {
            seen.push(wait.as_millis());
            wait = longer(wait);
        }

        assert_eq!(seen, [100, 200, 400, 800, 1000]);
    }

    /// qa: a fake daemon that reports each request's whole line.
    fn serve_lines(stream: UnixStream, seen: &mpsc::Sender<String>, hang_up: bool) {
        let Ok(mut writer) = stream.try_clone() else {
            return;
        };
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            let Ok(request) = serde_json::from_str::<Value>(&line) else {
                return;
            };
            let method = request["method"].as_str().unwrap_or_default().to_string();
            let result = match method.as_str() {
                "initialize" => {
                    json!({"daemon_version": "9.9.9", "protocol_version": pb_proto::PROTOCOL_VERSION})
                }
                "patch.list" => json!({"patches": []}),
                _ => json!({}),
            };
            let _ = seen.send(line.clone());
            let answer = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
            if writeln!(writer, "{answer}").is_err() || (hang_up && method == "subscribe") {
                return;
            }
        }
    }

    /// qa: the picked patch reaches the link just as the daemon goes away;
    /// after the reconnect the page must still follow it.
    #[test]
    fn a_patch_watched_as_the_link_breaks_is_followed_after_the_reconnect() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, seen) = mpsc::channel();
        std::thread::spawn(move || {
            let (first, _) = listener.accept().expect("accept 1");
            serve_lines(first, &seen_tx, true);
            let _ = seen_tx.send("--- second connection ---".into());
            let (second, _) = listener.accept().expect("accept 2");
            serve_lines(second, &seen_tx, false);
        });
        let (tell, heard) = mpsc::channel();
        let (follow, watch) = mpsc::channel();
        let (_answer, answers) = mpsc::channel();
        let patch: PatchId = serde_json::from_value(json!("00000000-0000-0000-0000-000000000001"))
            .expect("a patch id");
        follow.send(patch).expect("watch");
        std::thread::spawn(move || {
            run(&tell, calls(watch, answers, mpsc::channel().1), move || {
                Client::connect_to(&socket, "test")
            })
        });

        // The second connection must subscribe the patch; a link that lost
        // it never does, and the wait runs out.
        let topic = format!("patch:{patch}");
        let mut lines: Vec<String> = Vec::new();
        let mut second = false;
        loop {
            let line = seen
                .recv_timeout(LONG)
                .unwrap_or_else(|_| panic!("the second connection subscribes {topic}: {lines:#?}"));
            second |= line.starts_with("---");
            let done = second && line.contains(&topic);
            lines.push(line);
            if done {
                break;
            }
        }
        drop(heard);
    }

    /// A fake daemon connection that answers each request with what `answer`
    /// makes of it, a result or an error; `None` hangs up without answering.
    fn serve_by(
        stream: UnixStream,
        seen: &mpsc::Sender<String>,
        answer: impl Fn(&Value) -> Option<Value>,
    ) {
        let Ok(mut writer) = stream.try_clone() else {
            return;
        };
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            let Ok(request) = serde_json::from_str::<Value>(&line) else {
                return;
            };
            let _ = seen.send(line.clone());
            let Some(reply) = answer(&request) else {
                return;
            };
            let mut reply = reply;
            reply["jsonrpc"] = json!("2.0");
            reply["id"] = request["id"].clone();
            if writeln!(writer, "{reply}").is_err() {
                return;
            }
        }
    }

    /// The usual answers: hello, an empty list, `{}` for anything else.
    fn usual(request: &Value) -> Value {
        match request["method"].as_str().unwrap_or_default() {
            "initialize" => {
                json!({"result": {"daemon_version": "9.9.9", "protocol_version": pb_proto::PROTOCOL_VERSION}})
            }
            "patch.list" => json!({"result": {"patches": []}}),
            _ => json!({"result": {}}),
        }
    }

    fn terminal() -> TerminalId {
        serde_json::from_value(json!("00000000-0000-0000-0001-000000000001")).expect("a terminal")
    }

    fn subscribes_terminal(request: &Value) -> bool {
        request["method"] == "subscribe"
            && request["params"]["topics"]
                .as_array()
                .is_some_and(|topics| {
                    topics
                        .iter()
                        .any(|t| t.as_str().is_some_and(|t| t.starts_with("terminal:")))
                })
    }

    #[test]
    fn a_refused_terminal_subscribe_tells_the_pane_and_keeps_the_link() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, seen) = mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            serve_by(stream, &seen_tx, |request| {
                Some(if subscribes_terminal(request) {
                    json!({"error": {"code": code::UNKNOWN_TERMINAL, "message": "no such terminal"}})
                } else {
                    usual(request)
                })
            });
        });
        let (tell, heard) = mpsc::channel();
        let (_follow, watch) = mpsc::channel();
        let (_answer, answers) = mpsc::channel();
        let (call, terminals) = mpsc::channel();
        call.send(TerminalCall::Watch(terminal())).expect("watch");
        std::thread::spawn(move || {
            run(&tell, calls(watch, answers, terminals), move || {
                Client::connect_to(&socket, "test")
            })
        });

        let mut told = Vec::new();
        loop {
            let item = heard.recv_timeout(LONG).expect("the link tells the pane");
            if let Heard::Refused {
                terminal: refused,
                code: got,
                ..
            } = &item
            {
                assert_eq!((*refused, *got), (terminal(), code::UNKNOWN_TERMINAL));
                break;
            }
            told.push(item);
        }
        assert!(
            !told.iter().any(|item| matches!(item, Heard::Lost(_))),
            "a refusal is not a lost connection"
        );

        // Not marked watched: a later watch asks again.
        call.send(TerminalCall::Watch(terminal()))
            .expect("watch again");
        let mut asked = 0;
        while asked < 2 {
            let line = seen.recv_timeout(LONG).expect("the link subscribes again");
            let request: Value = serde_json::from_str(&line).expect("json");
            if subscribes_terminal(&request) {
                asked += 1;
            }
        }
        drop(heard);
    }

    #[test]
    fn a_terminal_subscribe_cut_by_a_break_is_tried_after_the_reconnect() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, seen) = mpsc::channel();
        std::thread::spawn(move || {
            let (first, _) = listener.accept().expect("accept 1");
            serve_by(first, &seen_tx, |request| {
                (!subscribes_terminal(request)).then(|| usual(request))
            });
            let _ = seen_tx.send("--- second connection ---".into());
            let (second, _) = listener.accept().expect("accept 2");
            serve_by(second, &seen_tx, |request| Some(usual(request)));
        });
        let (tell, heard) = mpsc::channel();
        let (_follow, watch) = mpsc::channel();
        let (_answer, answers) = mpsc::channel();
        let (call, terminals) = mpsc::channel();
        call.send(TerminalCall::Watch(terminal())).expect("watch");
        std::thread::spawn(move || {
            run(&tell, calls(watch, answers, terminals), move || {
                Client::connect_to(&socket, "test")
            })
        });

        let mut lines: Vec<String> = Vec::new();
        let mut second = false;
        loop {
            let line = seen.recv_timeout(LONG).unwrap_or_else(|_| {
                panic!("the second connection subscribes the terminal: {lines:#?}")
            });
            second |= line.starts_with("---");
            let request: Value = serde_json::from_str(&line).unwrap_or_default();
            let done = second && subscribes_terminal(&request);
            lines.push(line);
            if done {
                break;
            }
        }
        drop(heard);
    }

    #[test]
    fn the_conductors_replies_come_back() {
        let opened = serde_json::json!({ "terminal": terminal() });

        let open = answered(&Method::ConductorOpen, opened);
        let close = answered(&Method::ConductorClose, serde_json::json!({}));
        let unread = answered(&Method::ConductorOpen, serde_json::json!({}));

        assert!(matches!(
            open,
            Some(Heard::ConductorOpened { terminal: got }) if got == terminal()
        ));
        assert!(matches!(close, Some(Heard::ConductorClosed)));
        assert!(matches!(unread, Some(Heard::CommandRefused { .. })));
    }

    #[test]
    fn an_opened_shell_comes_back_with_its_terminal() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, _seen) = mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            serve_by(stream, &seen_tx, |request| {
                Some(match request["method"].as_str() {
                    Some("terminal.open") => json!({"result": {"terminal": terminal()}}),
                    _ => usual(request),
                })
            });
        });
        let patch: PatchId =
            serde_json::from_value(json!("00000000-0000-0000-0000-000000000001")).expect("an id");
        let (tell, heard) = mpsc::channel();
        let (command, commands) = mpsc::channel();
        let open = TerminalOpen::new(patch, pb_proto::TerminalKind::Shell);
        command.send(Method::TerminalOpen(open)).expect("a command");
        let sent = Calls {
            commands,
            ..calls(mpsc::channel().1, mpsc::channel().1, mpsc::channel().1)
        };
        std::thread::spawn(move || run(&tell, sent, move || Client::connect_to(&socket, "test")));

        let opened = loop {
            if let Heard::ShellOpened { patch, terminal } =
                heard.recv_timeout(LONG).expect("the shell")
            {
                break (patch, terminal);
            }
        };

        assert_eq!(opened, (patch, terminal()));
    }

    #[test]
    fn the_composers_calls_come_back_with_the_workflows_and_the_patch() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, _seen) = mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            serve_by(stream, &seen_tx, |request| {
                Some(match request["method"].as_str() {
                    Some("workflow.list") => json!({"result": {"workflows": []}}),
                    Some("patch.start") => {
                        json!({"result": {"patch": "00000000-0000-0000-0000-000000000007"}})
                    }
                    _ => usual(request),
                })
            });
        });
        let (tell, heard) = mpsc::channel();
        let (command, commands) = mpsc::channel();
        let repo = "/work/patchbay".to_string();
        let start = serde_json::from_value(json!({"repo": repo, "brief": "fix it"}))
            .expect("patch.start params");
        command
            .send(Method::WorkflowList { repo: repo.clone() })
            .expect("a command");
        command.send(Method::PatchStart(start)).expect("a command");
        let sent = Calls {
            commands,
            ..calls(mpsc::channel().1, mpsc::channel().1, mpsc::channel().1)
        };
        std::thread::spawn(move || run(&tell, sent, move || Client::connect_to(&socket, "test")));
        let next = |wanted: fn(&Heard) -> bool| loop {
            let item = heard.recv_timeout(LONG).expect("a reply");
            if wanted(&item) {
                return item;
            }
        };

        let listed = next(|item| matches!(item, Heard::Workflows { .. }));
        let started = next(|item| matches!(item, Heard::PatchStarted { .. }));

        assert!(matches!(
            listed,
            Heard::Workflows { repo: of, result: Ok(workflows) } if of == repo && workflows.is_empty()
        ));
        assert!(matches!(
            started,
            Heard::PatchStarted { patch } if patch.to_string().ends_with("07")
        ));
    }

    #[test]
    fn a_start_whose_reply_cannot_be_read_comes_back_refused() {
        let start = serde_json::from_value(json!({"repo": "/work/patchbay", "brief": "fix it"}))
            .expect("patch.start params");
        let command = Method::PatchStart(start);

        let heard = answered(&command, json!({"patch": 7}));

        let Some(Heard::CommandRefused { call, why }) = heard else {
            panic!("the composer waits for a reply");
        };
        assert_eq!(*call, command);
        assert!(why.why.contains("can't be read"), "{}", why.why);
        assert!(!why.unfinished);
    }

    #[test]
    fn a_start_cut_by_a_break_says_the_patch_may_have_started() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, _seen) = mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            serve_by(stream, &seen_tx, |request| {
                (request["method"] != "patch.start").then(|| usual(request))
            });
        });
        let (tell, heard) = mpsc::channel();
        let (command, commands) = mpsc::channel();
        let start = serde_json::from_value(json!({"repo": "/work/patchbay", "brief": "fix it"}))
            .expect("patch.start params");
        let start = Method::PatchStart(start);
        command.send(start.clone()).expect("a command");
        let sent = Calls {
            commands,
            ..calls(mpsc::channel().1, mpsc::channel().1, mpsc::channel().1)
        };
        std::thread::spawn(move || run(&tell, sent, move || Client::connect_to(&socket, "test")));

        let (call, why) = loop {
            if let Heard::CommandRefused { call, why } = heard.recv_timeout(LONG).expect("a reply")
            {
                break (call, why);
            }
        };

        assert_eq!(*call, start);
        assert!(why.why.contains("may have started"), "{}", why.why);
        assert!(why.why.contains("patch list"), "{}", why.why);
        let next = heard.recv_timeout(LONG).expect("the break");
        assert!(matches!(next, Heard::Lost(why) if !why.contains("may have started")));
    }

    #[test]
    fn the_review_pages_reads_come_back_with_what_they_asked_for() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, _seen) = mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            serve_by(stream, &seen_tx, |request| {
                Some(match request["method"].as_str() {
                    Some("patch.diff") => json!({"result": {
                        "recorded": false, "files": [], "unified": "", "cut": false,
                    }}),
                    Some("patch.handoff") => {
                        json!({"error": {"code": code::INVALID_PARAMS, "message": "no handoff"}})
                    }
                    _ => usual(request),
                })
            });
        });
        let patch: PatchId =
            serde_json::from_value(json!("00000000-0000-0000-0000-000000000001")).expect("an id");
        let run_key: pb_proto::RunKey = "p1/build#1".parse().expect("a run key");
        let (tell, heard) = mpsc::channel();
        let (read, reviews) = mpsc::channel();
        read.send(ReviewCall::Diff { patch, run: None })
            .expect("a diff");
        read.send(ReviewCall::Handoff {
            patch,
            run: run_key.clone(),
        })
        .expect("a handoff");
        let sent = Calls {
            reviews,
            ..calls(mpsc::channel().1, mpsc::channel().1, mpsc::channel().1)
        };
        std::thread::spawn(move || run(&tell, sent, move || Client::connect_to(&socket, "test")));

        let diff = loop {
            if let Heard::Diff { result, .. } = heard.recv_timeout(LONG).expect("a diff reply") {
                break result;
            }
        };
        let handoff = loop {
            if let Heard::Handoff { run, result, .. } =
                heard.recv_timeout(LONG).expect("a handoff reply")
            {
                break (run, result);
            }
        };

        assert_eq!(diff, Ok(pb_proto::DiffView::unrecorded()));
        assert_eq!(handoff, (run_key, Err("no handoff".to_string())));
    }

    /// A fake daemon that serves every connection, reports each request's line
    /// and never answers `patch.start`.
    fn daemon(listener: UnixListener, seen: mpsc::Sender<String>) {
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let seen = seen.clone();
                std::thread::spawn(move || {
                    serve_by(stream, &seen, |request| {
                        if request["method"] == "patch.start" {
                            loop {
                                std::thread::park();
                            }
                        }
                        Some(usual(request))
                    });
                });
            }
        });
    }

    /// The bytes of the next `terminal.input` the daemon reads.
    fn next_input(seen: &mpsc::Receiver<String>) -> Vec<u8> {
        loop {
            let line = seen
                .recv_timeout(LONG)
                .expect("the input reaches the daemon");
            let request: Value = serde_json::from_str(&line).expect("json");
            if request["method"] == "terminal.input" {
                let bytes = request["params"]["bytes"].as_str().expect("bytes");
                return base64::engine::general_purpose::STANDARD
                    .decode(bytes)
                    .expect("base64");
            }
        }
    }

    fn key(byte: u8) -> TerminalCall {
        TerminalCall::Input {
            terminal: terminal(),
            bytes: vec![byte],
        }
    }

    #[test]
    fn typing_is_sent_while_the_daemon_is_quiet() {
        const KEYS: u8 = 10;
        const GAP: Duration = Duration::from_millis(20);
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let (seen_tx, seen) = mpsc::channel();
        daemon(UnixListener::bind(&socket).expect("bind"), seen_tx);
        let (tell, heard) = mpsc::channel();
        let (call, terminals) = mpsc::channel();
        let sent = calls(mpsc::channel().1, mpsc::channel().1, terminals);
        std::thread::spawn(move || run(&tell, sent, move || Client::connect_to(&socket, "test")));
        while !matches!(
            heard.recv_timeout(LONG).expect("the link"),
            Heard::Patches(_)
        ) {}

        // A gap before each key, so the link is back in its wait when the key is typed.
        let mut took = Vec::new();
        for byte in 0..KEYS {
            while seen.recv_timeout(GAP).is_ok() {}
            let typed = std::time::Instant::now();
            call.send(key(byte)).expect("type");
            assert_eq!(next_input(&seen), [byte]);
            took.push(typed.elapsed());
        }

        // The median: one stall on a busy machine is not a key that waited for an event.
        took.sort();
        assert!(
            took[took.len() / 2] < WAIT / 4,
            "the keys took {took:?}: they waited for the event wait"
        );
        drop(heard);
    }

    #[test]
    fn typing_is_sent_while_a_slow_call_is_out() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let (seen_tx, seen) = mpsc::channel();
        daemon(UnixListener::bind(&socket).expect("bind"), seen_tx);
        let (tell, heard) = mpsc::channel();
        let (command, commands) = mpsc::channel();
        let (call, terminals) = mpsc::channel();
        let sent = Calls {
            commands,
            ..calls(mpsc::channel().1, mpsc::channel().1, terminals)
        };
        std::thread::spawn(move || run(&tell, sent, move || Client::connect_to(&socket, "test")));
        let start = serde_json::from_value(json!({"repo": "/work/patchbay", "brief": "fix it"}))
            .expect("patch.start params");
        command.send(Method::PatchStart(start)).expect("a command");
        while !seen
            .recv_timeout(LONG)
            .expect("the start reaches the daemon")
            .contains("patch.start")
        {}

        for byte in *b"abc" {
            call.send(key(byte)).expect("type");
        }

        let got: Vec<u8> = (0..3).flat_map(|_| next_input(&seen)).collect();
        assert_eq!(got, b"abc", "all of it, in the order typed");
        drop(heard);
    }

    #[test]
    fn typing_after_the_daemon_dropped_its_connection_is_sent_on_a_new_one() {
        let tmp = tempfile::TempDir::new_in("/tmp").expect("a temp dir");
        let socket = tmp.path().join("d.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (seen_tx, seen) = mpsc::channel();
        let (closed_tx, closed) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let (seen, closed) = (seen_tx.clone(), closed_tx.clone());
                std::thread::spawn(move || {
                    // Hangs up right after it answers a `terminal.input`.
                    let Ok(mut writer) = stream.try_clone() else {
                        return;
                    };
                    for line in BufReader::new(stream).lines() {
                        let Ok(line) = line else { return };
                        let Ok(request) = serde_json::from_str::<Value>(&line) else {
                            return;
                        };
                        let _ = seen.send(line.clone());
                        let typed = request["method"] == "terminal.input";
                        let mut reply = usual(&request);
                        reply["jsonrpc"] = json!("2.0");
                        reply["id"] = request["id"].clone();
                        if writeln!(writer, "{reply}").is_err() {
                            return;
                        }
                        if typed {
                            break;
                        }
                    }
                    drop(writer);
                    let _ = closed.send(());
                });
            }
        });
        let (tell, heard) = mpsc::channel();
        let (call, terminals) = mpsc::channel();
        let sent = calls(mpsc::channel().1, mpsc::channel().1, terminals);
        std::thread::spawn(move || run(&tell, sent, move || Client::connect_to(&socket, "test")));

        call.send(key(b'a')).expect("type");
        assert_eq!(next_input(&seen), b"a");
        closed.recv_timeout(LONG).expect("the daemon hangs up");
        // Time for the client to read the hang-up.
        while seen.recv_timeout(Duration::from_millis(100)).is_ok() {}
        call.send(key(b'b')).expect("type again");

        assert_eq!(next_input(&seen), b"b");
        drop(heard);
    }
}
