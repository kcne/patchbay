//! The protocol's semver and the check a daemon makes on `initialize`.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;
use std::sync::LazyLock;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use crate::error::{ErrorData, RpcError, code};

/// This build, as `patchbay` and `patchbayd` print it: the crate version and
/// the commit `just install` built from (`PATCHBAY_BUILD`), `dev` without one.
pub fn build() -> &'static str {
    static BUILD: LazyLock<String> = LazyLock::new(|| {
        let commit = option_env!("PATCHBAY_BUILD").unwrap_or("dev");
        format!("{} ({commit})", env!("CARGO_PKG_VERSION"))
    });
    &BUILD
}

/// The protocol version this build speaks.
pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(0, 14, 0);

/// A semver `major.minor.patch`, written as `"0.1.0"` on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ProtocolVersion {
    major: u64,
    minor: u64,
    patch: u64,
}

/// Text that isn't `major.minor.patch`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{text}` is not a version like 0.1.0")]
pub struct VersionError {
    text: String,
}

impl ProtocolVersion {
    /// The version `major.minor.patch`.
    pub const fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Compatible when the first non-zero component, and every one before it,
    /// match, as cargo reads versions: below 1.0 the minor is the breaking part.
    pub fn is_compatible(&self, other: &Self) -> bool {
        if self.major != other.major {
            return false;
        }
        if self.major > 0 {
            return true;
        }
        if self.minor != other.minor {
            return false;
        }
        self.minor > 0 || self.patch == other.patch
    }

    /// Whether a daemon on this version has all a `client` asks of it: the
    /// same major, and no lower minor.
    pub fn serves(&self, client: &Self) -> bool {
        self.major == client.major && self.minor >= client.minor
    }
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl FromStr for ProtocolVersion {
    type Err = VersionError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || VersionError {
            text: text.to_string(),
        };
        // `u64::from_str` takes a leading `+`; a version is digits only.
        let number = |part: &str| {
            if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
                return Err(invalid());
            }
            part.parse::<u64>().map_err(|_| invalid())
        };
        let parts: Vec<&str> = text.split('.').collect();
        let [major, minor, patch] = parts.as_slice() else {
            return Err(invalid());
        };
        Ok(Self::new(number(major)?, number(minor)?, number(patch)?))
    }
}

impl TryFrom<String> for ProtocolVersion {
    type Error = VersionError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<ProtocolVersion> for String {
    fn from(version: ProtocolVersion) -> Self {
        version.to_string()
    }
}

impl JsonSchema for ProtocolVersion {
    fn schema_name() -> Cow<'static, str> {
        "ProtocolVersion".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "Semver, `major.minor.patch`; compatible as cargo has it: below 1.0 the minor breaks.",
            "type": "string",
            "pattern": "^[0-9]+\\.[0-9]+\\.[0-9]+$"
        })
    }
}

/// Checks a client's version against this daemon's. `Err` is the
/// `version_mismatch` error to send back, naming both versions.
pub fn check_version(client: &ProtocolVersion) -> Result<(), RpcError> {
    if PROTOCOL_VERSION.is_compatible(client) {
        return Ok(());
    }
    Err(RpcError {
        code: code::VERSION_MISMATCH,
        message: format!("daemon speaks protocol {PROTOCOL_VERSION}, client {client}"),
        data: Some(ErrorData::VersionMismatch {
            daemon: PROTOCOL_VERSION,
            client: *client,
        }),
    })
}
