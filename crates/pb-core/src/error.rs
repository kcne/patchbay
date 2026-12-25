//! Why a domain value could not be built from its text or number.

/// A domain value was given text or a number it cannot hold.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// An id or name was the empty string.
    #[error("{kind} id must not be empty")]
    EmptyId {
        /// Which: `step`, `session`, `workflow` or `skill`.
        kind: &'static str,
    },
    /// A step id holds only lowercase letters, digits, `-` and `_`.
    #[error("invalid step id `{id}`: use lowercase letters, digits, `-` and `_`")]
    InvalidStepId {
        /// The text that was given.
        id: String,
    },
    /// Not a run key as `Display` writes one: `s<phase>/<step>[.<lane>]#<n>/…`.
    #[error("invalid run key `{key}`: expected a path like `p1/impl#2`")]
    InvalidRunKey {
        /// The text that was given.
        key: String,
    },
    /// Not a patch title: one line of 1 to 80 characters.
    #[error("invalid patch title: use one line of 1 to 80 characters")]
    InvalidPatchTitle,
    /// Run numbers start at 1.
    #[error("run number must be at least 1")]
    ZeroRunNumber,
    /// Not `claude-code`, `codex` or `acp:<name>`.
    #[error("unknown harness `{0}`: expected `claude-code`, `codex` or `acp:<name>`")]
    UnknownHarness(String),
    /// An ACP agent's name was the empty string.
    #[error("acp name must not be empty")]
    EmptyAcpName,
    /// A custom outcome used the name of a built-in outcome.
    #[error("`{0}` is a built-in outcome, not a custom one")]
    BuiltInOutcome(String),
    /// An outcome name that isn't a lowercase name of at most 63 characters.
    #[error(
        "invalid outcome `{0}`: use lowercase letters, digits, `-` or `_`, at most 63 characters, not starting with `-` or `_`"
    )]
    OutcomeName(String),
    /// A patch name holds only lowercase letters, digits and `-`, and starts with a letter or digit.
    #[error(
        "invalid patch name `{name}`: use lowercase letters, digits and `-`, not starting with `-`"
    )]
    InvalidPatchName {
        /// The text that was given.
        name: String,
    },
    /// A skill name is 1–64 lowercase letters, digits and `-`, with no `-`
    /// at either end or twice in a row.
    #[error(
        "invalid skill name `{name}`: use 1–64 lowercase letters, digits and single `-` inside"
    )]
    InvalidSkillName {
        /// The text that was given.
        name: String,
    },
    /// A skill is written `<source>:<name>`, and the source is one Patchbay knows.
    #[error("invalid skill `{reference}`: name its source, `project:<name>` or `library:<name>`")]
    UnknownSkillSource {
        /// The text that was given.
        reference: String,
    },
    /// A permission rule was empty or only whitespace.
    #[error("a permission rule must not be blank")]
    BlankPermissionRule,
}
