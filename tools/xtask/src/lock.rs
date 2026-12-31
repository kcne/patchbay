//! Locked tests: acceptance tests that must stay as written.
//!
//! `.work/locks.json` holds each locked test as the tokens of the function with
//! its attributes, so line breaks, wrapping and plain comments may change but
//! code may not. rustfmt can also change code, such as the braces of a match
//! arm, so only a test it would leave alone can be locked. Tokens rather than
//! items, to see tests inside `proptest!`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use serde::{Deserialize, Serialize};

use crate::green;

/// Where the locks are, under the worktree.
const LOCKS: &str = ".work/locks.json";

/// The workspace's edition, which rustfmt doesn't read from `Cargo.toml`.
const EDITION: &str = "2024";

/// One locked test.
#[derive(Debug, Serialize, Deserialize)]
struct Lock {
    file: PathBuf,
    /// The function's name, with the modules around it.
    test: String,
    /// Every function of that name there, so a copy can't stand in for it.
    code: Vec<String>,
}

/// One function found in a file.
struct Function {
    code: String,
    is_test: bool,
}

/// The functions of a file by their path, `module::name`.
type Functions = BTreeMap<String, Vec<Function>>;

/// Records each named test as it is written now in `.work/locks.json`.
/// Records nothing when a name is no test anywhere, or when `cargo fmt` would
/// change one of the tests: the lock would then forbid formatting it.
pub fn lock(dir: &Path, names: &[String]) -> Result<()> {
    let mut locks = read(dir)?;
    let wanted: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    let mut missing = wanted.clone();
    for file in green::rust_files(dir)? {
        let path = dir.join(&file);
        let text = read_source(&path)?;
        let mut tests = functions(&path, &text)?;
        tests.retain(|test, matches| {
            wanted.contains(name_of(test)) && matches.iter().any(|f| f.is_test)
        });
        if tests.is_empty() {
            continue;
        }
        let mut formatted = functions(&path, &rustfmt(dir, &file, &text)?)?;
        for (test, matches) in tests {
            missing.remove(name_of(&test));
            let code = codes(matches);
            if codes(formatted.remove(&test).unwrap_or_default()) != code {
                bail!(
                    "{}: cargo fmt would change {test}; run it, then lock",
                    file.display()
                );
            }
            locks.retain(|lock| lock.file != file || lock.test != test);
            locks.push(Lock {
                file: file.clone(),
                test,
                code,
            });
        }
    }
    if !missing.is_empty() {
        let missing: Vec<&str> = missing.into_iter().collect();
        bail!("no test named {}", missing.join(", "));
    }
    let path = dir.join(LOCKS);
    std::fs::create_dir_all(dir.join(".work")).context("making .work/")?;
    let text = serde_json::to_string_pretty(&locks)?;
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))
}

/// The locked tests that are not as written, one line each.
pub fn broken(dir: &Path) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    for lock in read(dir)? {
        let path = dir.join(&lock.file);
        let mut now = if path.exists() {
            functions(&path, &read_source(&path)?)?
        } else {
            Functions::new()
        };
        let now = now.remove(&lock.test).unwrap_or_default();
        if now.iter().map(|f| &f.code).eq(&lock.code) {
            continue;
        }
        let how = if now.is_empty() {
            "is gone"
        } else if now.iter().any(|f| ignores(&f.code))
            && !lock.code.iter().any(|code| ignores(code))
        {
            "gained #[ignore]"
        } else {
            "changed"
        };
        lines.push(format!("{}: {} {how}", lock.file.display(), lock.test));
    }
    Ok(lines)
}

/// Whether the tokens hold `#[ignore…]`, also behind `cfg_attr`.
fn ignores(code: &str) -> bool {
    code.contains("# [ ignore ") || (code.contains("# [ cfg_attr ") && code.contains(" ignore "))
}

fn read(dir: &Path) -> Result<Vec<Lock>> {
    let path = dir.join(LOCKS);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn read_source(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

/// `text` as `cargo fmt` would leave it. Goes through stdin, so rustfmt
/// doesn't follow the file's `mod` lines into other files.
fn rustfmt(dir: &Path, file: &Path, text: &str) -> Result<String> {
    let mut child = Command::new("rustfmt")
        .current_dir(dir)
        .args(["--edition", EDITION])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running rustfmt")?;
    // rustfmt reads all of its input before it writes. Taking stdin closes it.
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .context("writing to rustfmt")?;
    }
    let output = child.wait_with_output().context("waiting for rustfmt")?;
    if !output.status.success() {
        bail!(
            "rustfmt can't format {}: {}",
            file.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?)
}

/// The last part of `module::name`.
fn name_of(test: &str) -> &str {
    test.rsplit("::").next().unwrap_or(test)
}

fn codes(functions: Vec<Function>) -> Vec<String> {
    functions.into_iter().map(|f| f.code).collect()
}

/// The tests of `text`, the source at `path`: each name with its code as
/// tokens, so that formatting and plain comments don't count.
pub(crate) fn tests(path: &Path, text: &str) -> Result<Vec<(String, String)>> {
    let mut tests = Vec::new();
    for (test, matches) in functions(path, text)? {
        for function in matches.into_iter().filter(|function| function.is_test) {
            tests.push((name_of(&test).to_string(), function.code));
        }
    }
    Ok(tests)
}

/// The functions of `text`, the source at `path`.
fn functions(path: &Path, text: &str) -> Result<Functions> {
    let tokens = TokenStream::from_str(text)
        .map_err(|error| anyhow::anyhow!("parsing {}: {error}", path.display()))?;
    let mut found = Functions::new();
    collect(tokens, "", &mut found);
    Ok(found)
}

/// Adds every function in `tokens`, at any depth, under `module`.
fn collect(tokens: TokenStream, module: &str, found: &mut Functions) {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    for (at, token) in tokens.iter().enumerate() {
        match token {
            TokenTree::Group(group) => {
                // `mod name { … }` adds to the path; any other group doesn't.
                let inner = match (at.checked_sub(2), group.delimiter()) {
                    (Some(start), Delimiter::Brace) if is_ident(&tokens[start], "mod") => {
                        format!("{module}{}::", tokens[at - 1])
                    }
                    _ => module.to_string(),
                };
                collect(group.stream(), &inner, found);
            }
            TokenTree::Ident(ident) if ident == "fn" => {
                if let Some(TokenTree::Ident(name)) = tokens.get(at + 1) {
                    found
                        .entry(format!("{module}{name}"))
                        .or_default()
                        .push(function(&tokens, at));
                }
            }
            _ => {}
        }
    }
}

/// The function whose `fn` keyword is at `at`: its attributes and qualifiers
/// before it, and everything up to its body.
fn function(tokens: &[TokenTree], at: usize) -> Function {
    let mut start = at;
    let mut is_test = false;
    while start > 0 {
        match &tokens[start - 1] {
            // An attribute: `#` then `[…]`.
            TokenTree::Group(group)
                if group.delimiter() == Delimiter::Bracket
                    && start >= 2
                    && is_punct(&tokens[start - 2], '#') =>
            {
                is_test |= is_test_attribute(group.stream());
                start -= 2;
            }
            // `pub`, `(crate)`, `async`, `unsafe`, `extern "C"`.
            TokenTree::Group(group) if group.delimiter() == Delimiter::Parenthesis => start -= 1,
            TokenTree::Ident(_) | TokenTree::Literal(_) => start -= 1,
            _ => break,
        }
    }
    let end = tokens[at..]
        .iter()
        .position(|token| match token {
            TokenTree::Group(group) => group.delimiter() == Delimiter::Brace,
            other => is_punct(other, ';'),
        })
        .map_or(tokens.len(), |offset| at + offset + 1);
    Function {
        code: canonical(&tokens[start..end]),
        is_test,
    }
}

/// Whether an attribute's path is `test` or ends in `::test`, as in
/// `#[tokio::test(start_paused = true)]`.
fn is_test_attribute(attribute: TokenStream) -> bool {
    attribute
        .into_iter()
        .take_while(|token| matches!(token, TokenTree::Ident(_)) || is_punct(token, ':'))
        .last()
        .is_some_and(|token| is_ident(&token, "test"))
}

/// The tokens with one space between them. Leaves out what rustfmt changes
/// when it wraps a line: whether punctuation touches the next token, and the
/// comma before a closing delimiter.
fn canonical(tokens: &[TokenTree]) -> String {
    let mut words = Vec::new();
    for token in tokens {
        let TokenTree::Group(group) = token else {
            words.push(token.to_string());
            continue;
        };
        let (open, close) = match group.delimiter() {
            Delimiter::Parenthesis => ("(", ")"),
            Delimiter::Brace => ("{", "}"),
            Delimiter::Bracket => ("[", "]"),
            Delimiter::None => ("", ""),
        };
        let mut inner: Vec<TokenTree> = group.stream().into_iter().collect();
        if inner.last().is_some_and(|last| is_punct(last, ',')) {
            inner.pop();
        }
        words.extend([open.to_string(), canonical(&inner), close.to_string()]);
    }
    words.join(" ")
}

fn is_ident(token: &TokenTree, name: &str) -> bool {
    matches!(token, TokenTree::Ident(ident) if ident == name)
}

fn is_punct(token: &TokenTree, punct: char) -> bool {
    matches!(token, TokenTree::Punct(found) if found.as_char() == punct)
}
