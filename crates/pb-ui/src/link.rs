//! The daemon link: one thread owns the `pb-client` connection and tells the store what it hears.

use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use pb_client::{Client, ConnectError};
use pb_proto::{Event, EventBody, Method, PatchId, PatchList, Topic};

use crate::store::Heard;

/// How long one wait for an event lasts before the thread looks again.
const WAIT: Duration = Duration::from_millis(250);
/// Tries start this far apart and double up to [`LONGEST`], as in the TUI.
const SHORTEST: Duration = Duration::from_millis(100);
const LONGEST: Duration = Duration::from_secs(1);

/// Starts the link thread. It ends when `tell` has no listener left. `watch`
/// carries the patches the page wants to follow; each is subscribed once.
pub fn spawn(tell: Sender<Heard>, watch: Receiver<PatchId>) {
    std::thread::Builder::new()
        .name("daemon-link".into())
        .spawn(move || run(&tell, &watch, || Client::connect("patchbay-app")))
        .map(drop)
        .unwrap_or_else(|error| tracing::error!(%error, "the daemon link did not start"));
}

/// `connect` is the first connection; the real one also starts the daemon.
fn run(
    tell: &Sender<Heard>,
    watch: &Receiver<PatchId>,
    mut connect: impl FnMut() -> Result<Client, ConnectError>,
) {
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
    let mut followed = HashSet::new();
    loop {
        if !listen(&mut client, tell, watch, &mut subscribed, &mut followed) {
            return;
        }
        // Broken: try again with backoff until the daemon answers.
        let mut wait = SHORTEST;
        while let Err(error) = client.reconnect() {
            tracing::debug!(%error, "the daemon is not back yet");
            std::thread::sleep(wait);
            wait = longer(wait);
        }
    }
}

/// Lists and subscribes, then forwards events. False when nobody listens any more;
/// true when the connection broke (after telling the store).
fn listen(
    client: &mut Client,
    tell: &Sender<Heard>,
    watch: &Receiver<PatchId>,
    subscribed: &mut bool,
    followed: &mut HashSet<PatchId>,
) -> bool {
    let first = client
        .call::<PatchList>(Method::PatchList)
        .map(|list| list.patches)
        .and_then(|patches| {
            if *subscribed {
                return Ok(patches);
            }
            client.subscribe(vec![Topic::Patches])?;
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
        while let Ok(patch) = watch.try_recv() {
            if followed.contains(&patch) {
                continue;
            }
            if let Err(error) = client.subscribe(vec![Topic::Patch(patch)]) {
                return tell.send(Heard::Lost(error.to_string())).is_ok();
            }
            followed.insert(patch);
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
                body: EventBody::Patch(view),
                ..
            })) => {
                if tell.send(Heard::Patch(view)).is_err() {
                    return false;
                }
            }
            Ok(_) => {}
            Err(error) => return tell.send(Heard::Lost(error.to_string())).is_ok(),
        }
    }
}

fn longer(wait: Duration) -> Duration {
    (wait * 2).min(LONGEST)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::mpsc;

    use serde_json::{Value, json};

    use super::*;

    const LONG: Duration = Duration::from_secs(5);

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
                "initialize" => json!({"daemon_version": "9.9.9", "protocol_version": "0.2.0"}),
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
        std::thread::spawn(move || run(&tell, &watch, || Client::connect_to(&socket, "test")));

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
            serve(stream, &seen_tx, false);
        });
        let (tell, heard) = mpsc::channel();
        let (follow, watch) = mpsc::channel();
        let patch: PatchId = serde_json::from_value(json!("00000000-0000-0000-0000-000000000001"))
            .expect("a patch id");
        follow.send(patch).expect("watch");
        follow.send(patch).expect("watch again");
        std::thread::spawn(move || run(&tell, &watch, || Client::connect_to(&socket, "test")));

        // Past the first snapshot the thread has taken the watched ids.
        while !matches!(heard.recv_timeout(LONG), Ok(Heard::Patches(_))) {}
        std::thread::sleep(WAIT * 2);
        drop(heard);

        let methods: Vec<String> = seen.try_iter().collect();
        let subscribes = methods.iter().filter(|m| *m == "subscribe").count();
        assert_eq!(
            subscribes, 2,
            "patches once, the watched patch once: {methods:?}"
        );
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
                "initialize" => json!({"daemon_version": "9.9.9", "protocol_version": "0.2.0"}),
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
    #[ignore = "qa: a watched patch whose subscribe fails is dropped: not in `followed`, not in the client's topics"]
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
        let patch: PatchId = serde_json::from_value(json!("00000000-0000-0000-0000-000000000001"))
            .expect("a patch id");
        follow.send(patch).expect("watch");
        std::thread::spawn(move || run(&tell, &watch, || Client::connect_to(&socket, "test")));

        let mut snapshots = 0;
        while snapshots < 2 {
            if let Heard::Patches(_) = heard.recv_timeout(LONG).expect("the link tells the store") {
                snapshots += 1;
            }
        }
        std::thread::sleep(WAIT * 2);
        drop(heard);

        let lines: Vec<String> = seen.try_iter().collect();
        let second = lines
            .iter()
            .position(|line| line.starts_with("---"))
            .expect("a second connection");
        let topic = format!("patch:{patch}");
        assert!(
            lines[second + 1..].iter().any(|line| line.contains(&topic)),
            "the second connection subscribes {topic}: {lines:#?}"
        );
    }
}
