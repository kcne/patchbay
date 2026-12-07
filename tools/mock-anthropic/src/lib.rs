//! Scripted Anthropic Messages API for end-to-end tests.

use std::future::Future;

use tokio::net::TcpListener;

mod script;

pub use script::{Block, Script, Turn};

/// What a served script came to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// How many of the script's turns were given.
    pub served: usize,
    /// The requests answered without using up a turn.
    pub side_calls: Vec<String>,
    /// Why each refused request was refused.
    pub refused: Vec<String>,
}

/// Serves `script` on `listener` until `stop` resolves.
pub async fn serve(
    listener: TcpListener,
    script: Script,
    stop: impl Future<Output = ()>,
) -> Report {
    todo!(
        "serve {listener:?} {script:?} {}",
        std::mem::size_of_val(&stop)
    )
}
