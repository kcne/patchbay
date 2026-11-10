//! `FakeHost`: an in-memory [`TerminalHost`] that records calls and plays scripted output.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::channel::Channel;
use crate::{
    Error, ExitReport, Subscription, TerminalHost, TerminalId, TerminalSize, TerminalSpec,
};

/// A call made on a [`FakeHost`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Call {
    /// `spawn`.
    Spawn {
        /// The terminal.
        id: TerminalId,
        /// What it was asked to run.
        spec: TerminalSpec,
    },
    /// `write`.
    Write {
        /// The terminal.
        id: TerminalId,
        /// The bytes typed.
        bytes: Vec<u8>,
    },
    /// `resize`.
    Resize {
        /// The terminal.
        id: TerminalId,
        /// The new size.
        size: TerminalSize,
    },
    /// `kill`.
    Kill {
        /// The terminal.
        id: TerminalId,
    },
}

/// Records what it is asked and plays what a test scripts.
#[derive(Debug, Default)]
pub struct FakeHost {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    calls: Vec<Call>,
    terminals: HashMap<TerminalId, Arc<Channel>>,
}

impl FakeHost {
    /// An empty fake.
    pub fn new() -> Self {
        Self::default()
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The calls so far, in order.
    pub fn calls(&self) -> Vec<Call> {
        self.inner().calls.clone()
    }

    /// Makes the terminal print `bytes` to its subscribers. Unknown ids are ignored.
    pub fn play(&self, id: &TerminalId, bytes: &[u8]) {
        if let Some(channel) = self.inner().terminals.get(id) {
            channel.push(bytes.to_vec());
        }
    }

    /// Ends the terminal with `report`. Unknown ids are ignored.
    pub fn exit(&self, id: &TerminalId, report: ExitReport) {
        if let Some(channel) = self.inner().terminals.get(id) {
            channel.finish(report);
        }
    }

    /// Records `call` and returns the terminal, if it runs.
    fn live(&self, id: &TerminalId, call: Call) -> Result<Arc<Channel>, Error> {
        let mut inner = self.inner();
        inner.calls.push(call);
        let channel = inner.terminals.get(id).ok_or(Error::Unknown(*id))?;
        if channel.exit().is_some() {
            return Err(Error::Ended(*id));
        }
        Ok(channel.clone())
    }
}

impl TerminalHost for FakeHost {
    fn spawn(&self, id: TerminalId, spec: TerminalSpec) -> Result<Subscription, Error> {
        let mut inner = self.inner();
        inner.calls.push(Call::Spawn { id, spec });
        if inner.terminals.get(&id).is_some_and(|c| c.exit().is_none()) {
            return Err(Error::Taken(id));
        }
        let channel = Arc::new(Channel::new(1024));
        let subscription = channel.subscribe();
        inner.terminals.insert(id, channel);
        Ok(subscription)
    }

    fn subscribe(&self, id: &TerminalId) -> Result<Subscription, Error> {
        let inner = self.inner();
        let channel = inner.terminals.get(id).ok_or(Error::Unknown(*id))?;
        Ok(channel.subscribe())
    }

    fn write(&self, id: &TerminalId, bytes: &[u8]) -> Result<(), Error> {
        let call = Call::Write {
            id: *id,
            bytes: bytes.to_vec(),
        };
        self.live(id, call).map(|_| ())
    }

    fn resize(&self, id: &TerminalId, size: TerminalSize) -> Result<(), Error> {
        self.live(id, Call::Resize { id: *id, size }).map(|_| ())
    }

    /// Records the call; the terminal ends when the test calls [`FakeHost::exit`].
    fn kill(&self, id: &TerminalId) -> Result<(), Error> {
        let mut inner = self.inner();
        inner.calls.push(Call::Kill { id: *id });
        match inner.terminals.get(id) {
            Some(_) => Ok(()),
            None => Err(Error::Unknown(*id)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::Output;

    async fn next(sub: &mut Subscription) -> Option<Output> {
        tokio::time::timeout(Duration::from_secs(5), sub.next())
            .await
            .unwrap()
    }

    fn id() -> TerminalId {
        TerminalId::from_uuid(uuid::Uuid::from_u128(1))
    }

    fn spec() -> TerminalSpec {
        TerminalSpec {
            program: "claude".into(),
            args: vec![],
            workdir: PathBuf::from("/tmp"),
            env: vec![],
            size: TerminalSize {
                rows: 24,
                columns: 80,
            },
        }
    }

    #[tokio::test]
    async fn the_fake_host_records_input_and_plays_scripted_output() {
        let host = FakeHost::new();
        let size = TerminalSize {
            rows: 40,
            columns: 120,
        };
        let mut first = host.spawn(id(), spec()).unwrap();
        host.play(&id(), b"first");
        let mut sub = host.subscribe(&id()).unwrap();

        host.write(&id(), b"hi").unwrap();
        host.resize(&id(), size).unwrap();
        host.kill(&id()).unwrap();
        host.play(&id(), b"out");
        let report = ExitReport::Code(0);
        host.exit(&id(), report.clone());

        assert_eq!(
            host.calls(),
            vec![
                Call::Spawn {
                    id: id(),
                    spec: spec()
                },
                Call::Write {
                    id: id(),
                    bytes: b"hi".to_vec()
                },
                Call::Resize { id: id(), size },
                Call::Kill { id: id() },
            ]
        );
        assert_eq!(
            next(&mut first).await,
            Some(Output::Bytes(b"first".to_vec()))
        );
        assert_eq!(next(&mut first).await, Some(Output::Bytes(b"out".to_vec())));
        assert_eq!(next(&mut sub).await, Some(Output::Bytes(b"out".to_vec())));
        assert_eq!(next(&mut sub).await, Some(Output::Exited(report)));
    }

    #[tokio::test]
    async fn the_fake_hosts_spawning_subscription_is_lossless() {
        let host = FakeHost::new();
        let mut sub = host.spawn(id(), spec()).unwrap();
        // More chunks than the channel holds, all before the first read.
        for _ in 0..3000 {
            host.play(&id(), b"x");
        }
        host.exit(&id(), ExitReport::Code(0));

        let mut received = 0;
        while let Some(item) = next(&mut sub).await {
            match item {
                Output::Bytes(bytes) => received += bytes.len(),
                Output::Missed { .. } => panic!("the spawning subscription missed bytes"),
                Output::Exited(_) => {}
            }
        }

        assert_eq!(received, 3000);
    }
}
