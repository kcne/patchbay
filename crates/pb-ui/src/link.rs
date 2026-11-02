//! The daemon link: one thread owns the `pb-client` connection and tells the store what it hears.

use std::sync::mpsc::Sender;
use std::time::Duration;

use pb_client::Client;
use pb_proto::{Event, EventBody, Method, PatchList, Topic};

use crate::store::Heard;

/// How long one wait for an event lasts before the thread looks again.
const WAIT: Duration = Duration::from_millis(250);
/// Tries start this far apart and double up to [`LONGEST`], as in the TUI.
const SHORTEST: Duration = Duration::from_millis(100);
const LONGEST: Duration = Duration::from_secs(1);

/// Starts the link thread. It ends when `tell` has no listener left.
pub fn spawn(tell: Sender<Heard>) {
    std::thread::Builder::new()
        .name("daemon-link".into())
        .spawn(move || run(&tell))
        .map(drop)
        .unwrap_or_else(|error| tracing::error!(%error, "the daemon link did not start"));
}

fn run(tell: &Sender<Heard>) {
    let mut wait = SHORTEST;
    // Connecting also starts the daemon when it is not running.
    let mut client = loop {
        match Client::connect("patchbay-app") {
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
    loop {
        if !listen(&mut client, tell) {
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
fn listen(client: &mut Client, tell: &Sender<Heard>) -> bool {
    let first = client
        .call::<PatchList>(Method::PatchList)
        .map(|list| list.patches)
        .and_then(|patches| client.subscribe(vec![Topic::Patches]).map(|()| patches));
    match first {
        Ok(patches) => {
            if tell.send(Heard::Back).is_err() || tell.send(Heard::Patches(patches)).is_err() {
                return false;
            }
        }
        Err(error) => return tell.send(Heard::Lost(error.to_string())).is_ok(),
    }
    loop {
        match client.next_event(WAIT) {
            Ok(Some(Event {
                body: EventBody::Patches(patches),
                ..
            })) => {
                if tell.send(Heard::Patches(patches)).is_err() {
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
    use super::*;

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
}
