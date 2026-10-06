//! Newtype IDs. pb-core never creates runtime IDs: the daemon generates them
//! and passes them in through commands.

use std::borrow::Cow;
use std::fmt;
use std::num::NonZeroU32;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ParseError;

/// Declares an ID that wraps a [`Uuid`] made by the daemon.
macro_rules! uuid_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            /// Wraps an id the daemon generated.
            pub fn from_uuid(id: Uuid) -> Self {
                Self(id)
            }

            /// The underlying [`Uuid`].
            pub fn as_uuid(&self) -> Uuid {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

uuid_id!(
    /// A patch: one piece of work going through a workflow.
    PatchId
);
uuid_id!(
    /// A terminal: the process behind a run, in a PTY.
    TerminalId
);
uuid_id!(
    /// An ask: a question a patch puts to a person in the ask queue.
    AskId
);
uuid_id!(
    /// A repo: a git repository registered with Patchbay.
    RepoId
);

/// Declares an ID written by hand in a workflow file; never empty.
macro_rules! text_id {
    ($(#[$doc:meta])* $name:ident, $kind:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// Parses an id; fails on the empty string.
            pub fn new(id: impl Into<String>) -> Result<Self, ParseError> {
                let id = id.into();
                if id.is_empty() {
                    return Err(ParseError::EmptyId { kind: $kind });
                }
                Ok(Self(id))
            }

            /// The id as written in the workflow.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = ParseError;

            fn try_from(id: String) -> Result<Self, Self::Error> {
                Self::new(id)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl JsonSchema for $name {
            fn schema_name() -> Cow<'static, str> {
                stringify!($name).into()
            }

            fn json_schema(_: &mut SchemaGenerator) -> Schema {
                json_schema!({ "type": "string", "minLength": 1 })
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

text_id!(
    /// A step's id as written in the workflow (`id = "plan"`).
    StepId,
    "step"
);
text_id!(
    /// A workflow's file stem (`feature.toml` → `feature`).
    WorkflowId,
    "workflow"
);

/// One execution of a step in a patch; starts at 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct RunNumber(NonZeroU32);

impl RunNumber {
    /// The first run of a step.
    pub const FIRST: Self = Self(NonZeroU32::MIN);

    /// Parses a run number; fails on 0.
    pub fn new(n: u32) -> Result<Self, ParseError> {
        NonZeroU32::new(n)
            .map(Self)
            .ok_or(ParseError::ZeroRunNumber)
    }

    /// The run number as a plain integer.
    pub fn get(self) -> u32 {
        self.0.get()
    }

    /// The run a loop starts when it enters the step again.
    ///
    /// Saturates at `u32::MAX`; a loop cap stops a patch long before that.
    pub fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl TryFrom<u32> for RunNumber {
    type Error = ParseError;

    fn try_from(n: u32) -> Result<Self, Self::Error> {
        Self::new(n)
    }
}

impl From<RunNumber> for u32 {
    fn from(run: RunNumber) -> Self {
        run.get()
    }
}

impl fmt::Display for RunNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Declares an ID that is a position in a workflow list.
macro_rules! index_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(u32);

        impl $name {
            /// Wraps a position in the list.
            pub fn new(index: u32) -> Self {
                Self(index)
            }

            /// The position as a plain integer.
            pub fn get(self) -> u32 {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

index_id!(
    /// An edge's position in the workflow's `[[edge]]` list. Stable for a
    /// patch because the patch pins the workflow's fingerprint.
    EdgeId
);
index_id!(
    /// A lane's position in its fan-out's `lanes` list.
    LaneId
);
