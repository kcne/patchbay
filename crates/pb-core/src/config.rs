//! The repo config, `.patchbay/config.toml` (D39, D42): what a repo declares
//! once for every patch. Only `[workdir]` for now.

use std::fmt;
use std::str::FromStr;

use jiff::SignedDuration;
use serde::Deserialize;

use crate::ParseError;
use crate::workflow::table;

/// The repo config (D39, D42). Unknown keys are rejected.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoConfig {
    /// `[workdir]`: every new patch's workdir environment.
    pub workdir: WorkdirEnv,
}

/// `[workdir]`: a repo's workdir environment (D42). A patch stores the one
/// it opened with and keeps it for life.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkdirEnv {
    /// Run once the workdir exists, before the first run (copy `.env`,
    /// install dependencies, create a database).
    #[serde(default)]
    pub setup: Option<String>,
    /// Run before the workdir is removed.
    #[serde(default)]
    pub teardown: Option<String>,
    /// How long `setup` or `teardown` may run.
    #[serde(default)]
    pub timeout: ScriptTimeout,
}

/// How long setup or teardown may run before it counts as failed: positive,
/// 10 minutes by default. Written like `"90s"`, `"20m"` or `"1h30m"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct ScriptTimeout(SignedDuration);

/// Why `.patchbay/config.toml` couldn't be read.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RepoConfigError {
    /// The text is not TOML at all.
    #[error("not valid TOML: {message}")]
    Syntax {
        /// What the TOML parser said.
        message: String,
    },
    /// An unknown key, or a value of the wrong type.
    #[error("{}", located(path, message))]
    Shape {
        /// Where, as a TOML path like `workdir.setpu`.
        path: String,
        /// What is wrong there.
        message: String,
    },
}

impl RepoConfig {
    /// Parses `.patchbay/config.toml`; an empty file is the default config.
    pub fn from_toml(text: &str) -> Result<Self, RepoConfigError> {
        let table: toml::Table = text.parse().map_err(|error: toml::de::Error| {
            // The full report: it carries the line and column.
            RepoConfigError::Syntax {
                message: error.to_string().trim_end().to_string(),
            }
        })?;
        let raw: RawRepoConfig = serde_path_to_error::deserialize(toml::Value::Table(table))
            .map_err(|error| RepoConfigError::Shape {
                path: path_of(&error.path().to_string()),
                message: error.inner().message().to_string(),
            })?;
        Ok(Self {
            workdir: raw.workdir.unwrap_or_default(),
        })
    }
}

/// The file as written: every key optional.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRepoConfig {
    #[serde(default, deserialize_with = "table")]
    workdir: Option<WorkdirEnv>,
}

/// A `serde_path_to_error` path, empty for the whole file.
fn path_of(path: &str) -> String {
    if path == "." {
        String::new()
    } else {
        path.to_string()
    }
}

/// `message`, led by the TOML path it is about, if any.
fn located(path: &str, message: &str) -> String {
    if path.is_empty() {
        message.to_string()
    } else {
        format!("`{path}`: {message}")
    }
}

impl ScriptTimeout {
    /// The timeout when `[workdir]` sets none.
    pub const DEFAULT: Self = Self(SignedDuration::from_mins(10));

    /// A timeout of `duration`, if it is positive.
    pub fn new(duration: SignedDuration) -> Option<Self> {
        duration.is_positive().then_some(Self(duration))
    }

    /// The timeout as a duration.
    pub fn get(self) -> SignedDuration {
        self.0
    }
}

impl Default for ScriptTimeout {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl FromStr for ScriptTimeout {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse::<SignedDuration>()
            .ok()
            .and_then(Self::new)
            .ok_or_else(|| ParseError::InvalidTimeout {
                text: text.to_string(),
            })
    }
}

impl TryFrom<String> for ScriptTimeout {
    type Error = ParseError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl fmt::Display for ScriptTimeout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape_path(error: RepoConfigError) -> String {
        match error {
            RepoConfigError::Shape { path, .. } => path,
            other => panic!("expected a shape error, got {other:?}"),
        }
    }

    #[test]
    fn repo_config_reads_workdir() {
        let text = r#"
[workdir]
setup = "cp $PATCHBAY_REPO/.env . && pnpm install"
teardown = "dropdb --if-exists app_$PORT"
timeout = "20m"
"#;

        let config = RepoConfig::from_toml(text).unwrap();
        let empty = RepoConfig::from_toml("").unwrap();

        assert_eq!(
            config.workdir,
            WorkdirEnv {
                setup: Some("cp $PATCHBAY_REPO/.env . && pnpm install".to_string()),
                teardown: Some("dropdb --if-exists app_$PORT".to_string()),
                timeout: ScriptTimeout::new(SignedDuration::from_mins(20)).unwrap(),
            }
        );
        assert_eq!(empty.workdir, WorkdirEnv::default());
        assert_eq!(empty.workdir.timeout.get(), SignedDuration::from_mins(10));
    }

    #[test]
    fn repo_config_rejects_unknown_keys() {
        let top = RepoConfig::from_toml("shipp = \"pr\"\n").unwrap_err();
        let inside = RepoConfig::from_toml("[workdir]\nsetpu = \"pnpm install\"\n").unwrap_err();

        assert!(top.to_string().contains("shipp"), "{top}");
        assert_eq!(shape_path(inside.clone()), "workdir.setpu");
        assert!(inside.to_string().contains("setpu"), "{inside}");
    }

    #[test]
    fn workdir_that_is_not_a_table_is_an_error() {
        // Read positionally, this would set `setup` and `teardown` silently.
        let error = RepoConfig::from_toml("workdir = [\"a.sh\", \"b.sh\"]\n").unwrap_err();

        assert_eq!(shape_path(error), "workdir");
    }

    #[test]
    fn workdir_script_of_the_wrong_type_reports_its_path() {
        let error =
            RepoConfig::from_toml("[workdir]\nsetup = [\"pnpm\", \"install\"]\n").unwrap_err();

        assert_eq!(shape_path(error), "workdir.setup");
    }

    #[test]
    fn timeout_reads_a_duration() {
        let cases = [
            ("90s", SignedDuration::from_secs(90)),
            ("20m", SignedDuration::from_mins(20)),
            ("1h30m", SignedDuration::from_mins(90)),
        ];

        for (text, expected) in cases {
            let timeout: ScriptTimeout = text.parse().unwrap();

            assert_eq!(timeout.get(), expected, "{text}");
        }
    }

    #[test]
    fn timeout_must_be_positive() {
        for text in ["0s", "-5m", "nonsense"] {
            let parsed = text.parse::<ScriptTimeout>();

            assert!(parsed.is_err(), "{text} parsed as {parsed:?}");
        }
        let in_config = RepoConfig::from_toml("[workdir]\ntimeout = \"0s\"\n").unwrap_err();
        assert_eq!(shape_path(in_config), "workdir.timeout");
    }

    #[test]
    fn qa_timeout_of_the_wrong_type_or_shape_reports_its_path() {
        for text in [
            "[workdir]\ntimeout = 600\n",
            "[workdir]\ntimeout = \"\"\n",
            "[workdir]\ntimeout = \"-0s\"\n",
        ] {
            let error = RepoConfig::from_toml(text).unwrap_err();

            assert_eq!(shape_path(error), "workdir.timeout", "{text}");
        }
    }

    #[test]
    fn qa_inline_workdir_table_reads_like_a_table() {
        let inline = RepoConfig::from_toml("workdir = { setup = \"make\", timeout = \"90s\" }\n");

        assert_eq!(
            inline.unwrap().workdir,
            WorkdirEnv {
                setup: Some("make".to_string()),
                teardown: None,
                timeout: ScriptTimeout::new(SignedDuration::from_secs(90)).unwrap(),
            }
        );
    }

    #[test]
    fn qa_empty_workdir_table_is_the_default_env() {
        let config = RepoConfig::from_toml("[workdir]\n").unwrap();

        assert_eq!(config.workdir, WorkdirEnv::default());
    }

    #[test]
    fn qa_timeout_reads_spelled_out_and_iso_durations() {
        let cases = [
            ("20 minutes", SignedDuration::from_mins(20)),
            ("PT20M", SignedDuration::from_mins(20)),
            ("1h 30m", SignedDuration::from_mins(90)),
        ];

        for (text, expected) in cases {
            let timeout: ScriptTimeout = text.parse().unwrap();

            assert_eq!(timeout.get(), expected, "{text}");
            // What Display writes reads back the same.
            assert_eq!(timeout.to_string().parse::<ScriptTimeout>(), Ok(timeout));
        }
    }

    #[test]
    fn qa_syntax_error_is_not_a_shape_error() {
        let error = RepoConfig::from_toml("[workdir\nsetup = 1\n").unwrap_err();

        assert!(matches!(error, RepoConfigError::Syntax { .. }), "{error:?}");
    }
}
