//! `FakeHost`: an in-memory [`TerminalHost`] that records calls and plays scripted output.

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
pub struct FakeHost {}

impl FakeHost {
    /// An empty fake.
    pub fn new() -> Self {
        todo!()
    }
    /// The calls so far, in order.
    pub fn calls(&self) -> Vec<Call> {
        todo!()
    }
    /// Makes the terminal print `bytes` to its subscribers.
    pub fn play(&self, _id: &TerminalId, _bytes: &[u8]) {
        todo!()
    }
    /// Ends the terminal with `report`.
    pub fn exit(&self, _id: &TerminalId, _report: ExitReport) {
        todo!()
    }
}

impl TerminalHost for FakeHost {
    fn spawn(&self, _id: TerminalId, _spec: TerminalSpec) -> Result<(), Error> {
        todo!()
    }
    fn subscribe(&self, _id: &TerminalId) -> Result<Subscription, Error> {
        todo!()
    }
    fn write(&self, _id: &TerminalId, _bytes: &[u8]) -> Result<(), Error> {
        todo!()
    }
    fn resize(&self, _id: &TerminalId, _size: TerminalSize) -> Result<(), Error> {
        todo!()
    }
    fn kill(&self, _id: &TerminalId) -> Result<(), Error> {
        todo!()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::Output;

    async fn next(sub: &mut Subscription) -> Option<Output> {
        tokio::time::timeout(Duration::from_secs(5), sub.next()).await.unwrap()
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
            size: TerminalSize { rows: 24, columns: 80 },
        }
    }

    #[tokio::test]
    async fn the_fake_host_records_input_and_plays_scripted_output() {
        let host = FakeHost::new();
        let size = TerminalSize { rows: 40, columns: 120 };
        host.spawn(id(), spec()).unwrap();
        let mut sub = host.subscribe(&id()).unwrap();

        host.write(&id(), b"hi").unwrap();
        host.resize(&id(), size).unwrap();
        host.kill(&id()).unwrap();
        host.play(&id(), b"out");
        let report = ExitReport { code: Some(0), signal: None };
        host.exit(&id(), report.clone());

        assert_eq!(
            host.calls(),
            vec![
                Call::Spawn { id: id(), spec: spec() },
                Call::Write { id: id(), bytes: b"hi".to_vec() },
                Call::Resize { id: id(), size },
                Call::Kill { id: id() },
            ]
        );
        assert_eq!(next(&mut sub).await, Some(Output::Bytes(b"out".to_vec())));
        assert_eq!(next(&mut sub).await, Some(Output::Exited(report)));
    }
}
