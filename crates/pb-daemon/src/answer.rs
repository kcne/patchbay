//! Where answers come from.

/// Where answers come from: one line per ask, `None` once the input has ended.
pub(crate) trait Answers {
    fn line(&mut self) -> std::io::Result<Option<String>>;
}
