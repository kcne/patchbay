//! One terminal's output stream: what the reader pushes and subscribers receive.

use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::sync::{broadcast, mpsc};

use crate::{ExitReport, Subscription};

/// What travels to subscribers. `offset` counts bytes since the terminal started, so a
/// subscriber that lagged can tell how many bytes it missed.
#[derive(Debug, Clone)]
pub(crate) enum Item {
    Bytes { offset: u64, data: Vec<u8> },
    Exited { offset: u64, report: ExitReport },
}

impl Item {
    pub(crate) fn offset(&self) -> u64 {
        match self {
            Item::Bytes { offset, .. } | Item::Exited { offset, .. } => *offset,
        }
    }
}

/// Where a [`Subscription`] gets its items.
#[derive(Debug)]
pub(crate) enum Source {
    /// Bounded: a slow subscriber lags and is told what it missed.
    Broadcast(broadcast::Receiver<Item>),
    /// The spawning subscription's own queue: never drops, grows if nobody reads.
    Lossless(mpsc::UnboundedReceiver<Item>),
}

/// While the program runs, the sender and the bytes sent so far; once it ended, only the
/// report, so the output buffer goes with the last subscriber.
#[derive(Debug)]
enum State {
    Running {
        sender: broadcast::Sender<Item>,
        lossless: mpsc::UnboundedSender<Item>,
        total: u64,
    },
    Ended(ExitReport),
}

/// Broadcasts to all subscribers; a slow one lags, the sender never waits. The first
/// subscription, returned with the channel, has a queue of its own and never lags.
#[derive(Debug)]
pub(crate) struct Channel {
    state: Mutex<State>,
}

impl Channel {
    /// The channel and the lossless subscription from byte 0.
    pub(crate) fn new(capacity: usize) -> (Self, Subscription) {
        let (sender, _) = broadcast::channel(capacity.max(1));
        let (lossless, queue) = mpsc::unbounded_channel();
        let channel = Self {
            state: Mutex::new(State::Running {
                sender,
                lossless,
                total: 0,
            }),
        };
        (channel, Subscription::lossless(queue))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends `data` to the subscribers; after the end it is dropped.
    pub(crate) fn push(&self, data: Vec<u8>) {
        let mut state = self.state();
        let State::Running {
            sender,
            lossless,
            total,
        } = &mut *state
        else {
            return;
        };
        let offset = *total;
        *total += data.len() as u64;
        // No subscriber is fine for either: a dropped queue just stops receiving.
        let _ = lossless.send(Item::Bytes {
            offset,
            data: data.clone(),
        });
        let _ = sender.send(Item::Bytes { offset, data });
    }

    /// Ends the stream; later calls change nothing.
    pub(crate) fn finish(&self, report: ExitReport) {
        let mut state = self.state();
        if let State::Running {
            sender,
            lossless,
            total,
        } = &*state
        {
            let exited = Item::Exited {
                offset: *total,
                report: report.clone(),
            };
            let _ = lossless.send(exited.clone());
            let _ = sender.send(exited);
            // Dropping the senders here frees the buffers once subscribers have read them.
            *state = State::Ended(report);
        }
    }

    pub(crate) fn exit(&self) -> Option<ExitReport> {
        match &*self.state() {
            State::Running { .. } => None,
            State::Ended(report) => Some(report.clone()),
        }
    }

    pub(crate) fn subscribe(&self) -> Subscription {
        // Under the lock, so no item slips between reading the offset and subscribing.
        match &*self.state() {
            State::Running { sender, total, .. } => Subscription::live(sender.subscribe(), *total),
            State::Ended(report) => Subscription::ended(report.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::sync::broadcast::error::TryRecvError;

    use super::*;
    use crate::Output;

    #[test]
    fn finishing_drops_the_sender_so_the_buffer_can_go() {
        let (channel, _spawning) = Channel::new(8);
        let mut receiver = match &*channel.state() {
            State::Running { sender, .. } => sender.subscribe(),
            State::Ended(_) => panic!("a new channel runs"),
        };
        channel.push(b"x".to_vec());

        channel.finish(ExitReport::Code(0));

        assert!(matches!(receiver.try_recv(), Ok(Item::Bytes { .. })));
        assert!(matches!(receiver.try_recv(), Ok(Item::Exited { .. })));
        assert_eq!(receiver.try_recv().err(), Some(TryRecvError::Closed));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_subscriber_that_lags_again_and_again_still_counts_every_byte_and_sees_the_exit() {
        const CHUNKS: u64 = 200_000;
        let (channel, _spawning) = Channel::new(1);
        let channel = Arc::new(channel);
        let mut sub = channel.subscribe();
        let writer = channel.clone();
        let pushing = std::thread::spawn(move || {
            for _ in 0..CHUNKS {
                writer.push(vec![b'y']);
            }
            writer.finish(ExitReport::Code(0));
        });

        let (mut received, mut missed, mut exits) = (0, 0, 0);
        let reading = async {
            while let Some(item) = sub.next().await {
                match item {
                    Output::Bytes(bytes) => received += bytes.len() as u64,
                    Output::Missed { bytes } => missed += bytes,
                    Output::Exited(_) => exits += 1,
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(30), reading)
            .await
            .unwrap();
        pushing.join().unwrap();

        assert_eq!(exits, 1);
        assert_eq!(received + missed, CHUNKS);
    }
}
