//! JSON-RPC types, generated JSON Schema and protocol version.
//!
//! Types only: the daemon serves them (#224), the clients call them. One
//! [`Line`] is one JSON object on its own line of a byte stream.

mod answer_line;
mod error;
mod line;
mod method;
mod schema;
mod subscribe;
mod version;
mod view;

pub use answer_line::{AnswerLine, LineAction, LineError, read_answer};
pub use error::{ErrorData, ProtoError, RpcError, code, error_codes};
pub use line::{
    ErrorResponse, Line, Notification, Request, RequestId, Response, from_line, to_line,
};
pub use method::{
    AnswerAction, AskAnswer, AskList, Cleanup, DiffView, Empty, FileChange, Handoff,
    InitializeParams, InitializeResult, Method, PatchClose, PatchContinue, PatchDiff,
    PatchFollowUp, PatchInterrupt, PatchList, PatchRename, PatchStart, PatchStarted, Resolution,
    ReviewAnswer, RunHookParams, RunHookResult, TerminalClose, TerminalInput, TerminalOpen,
    TerminalOpenedResult, TerminalResize, WorkflowEntry, WorkflowList, WorkflowSource,
};
pub use pb_core::{
    AskId, AskKind, Autonomy, EdgeId, HarnessId, Outcome, PatchId, PatchStatus, ReviewScope,
    RunKey, StepId, StepKind, TerminalId, TerminalKind,
};
pub use schema::protocol_schema;
pub use subscribe::{
    Event, EventBody, Frame, FrameKind, RecordingLine, RunDoneSummary, RunEnded, Subscribe, Topic,
    TopicError, Unsubscribe, recording_schema,
};
pub use version::{PROTOCOL_VERSION, ProtocolVersion, VersionError, build, check_version};
pub use view::{
    AskView, EdgeView, GraphView, PatchSummary, PatchTerminalView, PatchView, RunState, RunView,
    StepView, Stuck, TakenEdge,
};

#[cfg(test)]
mod tests {
    use super::*;

    /// `pb-ui` builds `patch.start` with this crate's types alone.
    #[test]
    fn a_client_names_the_autonomy_patch_start_takes() {
        let start: PatchStart =
            serde_json::from_str(r#"{"repo":"/r","brief":"b","autonomy":"auto"}"#).expect("params");

        assert_eq!(start.autonomy, Some(Autonomy::Auto));
    }
}
