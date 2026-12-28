//! Locked tests: acceptance tests that must stay as written.
//!
//! `.work/locks.json` holds each locked test as the tokens of the function with
//! its attributes, so formatting and plain comments may change but code may
//! not. It reads tokens rather than items to see tests inside `proptest!`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use serde::{Deserialize, Serialize};

use crate::green;

/// Where the locks are, under the worktree.
const LOCKS: &str = ".work/locks.json";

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
    attributes: String,
}

/// The functions of a file by their path, `module::name`.
type Functions = BTreeMap<String, Vec<Function>>;

/// Records each named test as it is written now in `.work/locks.json`.
/// Records nothing when a name is no test anywhere.
pub fn lock(dir: &Path, names: &[String]) -> Result<()> {
    let mut locks = read(dir)?;
    let mut found = vec![false; names.len()];
    for file in green::rust_files(dir)? {
        for (test, matches) in functions(&dir.join(&file))? {
            let name = test.rsplit("::").next().unwrap_or(&test);
            let Some(index) = names.iter().position(|wanted| wanted == name) else {
                continue;
            };
            if !matches.iter().any(|f| f.attributes.contains("test")) {
                continue;
            }
            found[index] = true;
            locks.retain(|lock| lock.file != file || lock.test != test);
            locks.push(Lock {
                file: file.clone(),
                test,
                code: matches.into_iter().map(|f| f.code).collect(),
            });
        }
    }
    let missing: Vec<&str> = names
        .iter()
        .zip(found)
        .filter(|(_, found)| !found)
        .map(|(name, _)| name.as_str())
        .collect();
    if !missing.is_empty() {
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
            functions(&path)?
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
    code.contains("# [ignore") || (code.contains("# [cfg_attr") && code.contains("ignore"))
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

fn functions(path: &Path) -> Result<Functions> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let tokens = TokenStream::from_str(&text)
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
    let mut attributes = Vec::new();
    while start > 0 {
        match &tokens[start - 1] {
            // An attribute: `#` then `[…]`.
            TokenTree::Group(group)
                if group.delimiter() == Delimiter::Bracket
                    && start >= 2
                    && is_punct(&tokens[start - 2], '#') =>
            {
                attributes.push(group.to_string());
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
        code: tokens[start..end]
            .iter()
            .cloned()
            .collect::<TokenStream>()
            .to_string(),
        attributes: attributes.join(" "),
    }
}

fn is_ident(token: &TokenTree, name: &str) -> bool {
    matches!(token, TokenTree::Ident(ident) if ident == name)
}

fn is_punct(token: &TokenTree, punct: char) -> bool {
    matches!(token, TokenTree::Punct(found) if found.as_char() == punct)
}
