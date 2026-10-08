//! Restore points (D40): a patch's workdir recorded as commits in its private shadow repo.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::cli::{exclude_handoffs, run};
use crate::{CommitSha, GitError};

/// Files the user's repo doesn't track are left out above this size, unless overridden.
const DEFAULT_SIZE_LIMIT: u64 = 10 * 1024 * 1024;

/// Restore point `n` is the ref `refs/restore/<n>`, counting from 1; the highest is the latest.
const RESTORE_REFS: &str = "refs/restore/";

/// Variables through which the caller's environment would point git at another repo,
/// index or object store, or change how pathspecs read. Shadow commands never inherit them.
const CALLER_GIT_ENV: [&str; 11] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// Records one patch's workdir as restore points in its shadow repo and puts it back (D40).
pub trait RestorePoints {
    /// Records the workdir as a restore point; returns the latest one when its tree is identical.
    fn snapshot(&self) -> Result<RestorePoint, GitError>;
    /// Records the workdir, then makes it match `to`; returns the restore point of the replaced state.
    fn restore(&self, to: &RestorePoint) -> Result<RestorePoint, GitError>;
    /// Per-file line counts from `a` to `b`.
    fn diff_stat(&self, a: &RestorePoint, b: &RestorePoint) -> Result<Vec<FileStat>, GitError>;
    /// The restore point whose commit is `commit`, a full sha, e.g. read back from an event.
    fn restore_point(&self, commit: &str) -> Result<RestorePoint, GitError>;
}

/// A commit in a shadow repo and its tree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RestorePoint {
    /// The commit, under `refs/restore/<n>`.
    pub commit: CommitSha,
    /// The workdir's files as git stored them.
    pub tree: TreeSha,
}

/// A full tree sha, as `git write-tree` prints it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TreeSha(String);

impl TreeSha {
    pub(crate) fn new(sha: impl Into<String>) -> Self {
        Self(sha.into())
    }

    /// The sha in hex.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TreeSha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// One file's change between two restore points; the counts are `None` for a binary file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    /// The file, relative to the workdir.
    pub path: PathBuf,
    /// Lines added.
    pub added: Option<u32>,
    /// Lines removed.
    pub removed: Option<u32>,
}

/// One patch's shadow repo, over the `git` binary. Blocking, like [`crate::GitCli`].
#[derive(Debug, Clone)]
pub struct ShadowRepo {
    shadow: PathBuf,
    workdir: PathBuf,
    size_limit: u64,
}

impl ShadowRepo {
    /// Creates `shadow`, or opens it, as the shadow repo of `workdir`: a bare repo
    /// whose every command runs with `workdir` as its work tree, and which leaves out
    /// `.patchbay/handoffs/`. `alternates` is the user's repo's `objects` folder, when
    /// the workdir is in a repo: the shadow repo borrows its objects instead of copying
    /// them. All three paths must be absolute.
    pub fn init(
        shadow: &Path,
        workdir: &Path,
        alternates: Option<&Path>,
    ) -> Result<Self, GitError> {
        for path in [Some(shadow), Some(workdir), alternates]
            .into_iter()
            .flatten()
        {
            if path.is_relative() {
                return Err(GitError::RelativePath {
                    path: path.to_path_buf(),
                });
            }
        }
        // No templates: no sample hooks, and `info/exclude` holds only our line.
        let mut init = caller_free_git();
        init.args(["init", "--quiet", "--bare", "--template="])
            .arg(shadow);
        checked(&mut init, "init --bare", &[])?;
        exclude_handoffs(shadow)?;
        if let Some(objects) = alternates {
            write_alternates(shadow, objects)?;
        }
        Ok(Self {
            shadow: shadow.to_path_buf(),
            workdir: workdir.to_path_buf(),
            size_limit: DEFAULT_SIZE_LIMIT,
        })
    }

    /// Overrides the limit above which a file the user's repo doesn't track is left out.
    pub fn with_size_limit(self, bytes: u64) -> Self {
        Self {
            size_limit: bytes,
            ..self
        }
    }
}

impl ShadowRepo {
    /// `git` in the shadow repo, with the workdir as its work tree and cwd, and a fixed
    /// identity, so machines without `user.email` work too.
    fn git(&self) -> Command {
        let mut git = caller_free_git();
        git.env("GIT_DIR", &self.shadow)
            .env("GIT_WORK_TREE", &self.workdir)
            .env("GIT_AUTHOR_NAME", "Patchbay")
            .env("GIT_AUTHOR_EMAIL", "patchbay@localhost")
            .env("GIT_COMMITTER_NAME", "Patchbay")
            .env("GIT_COMMITTER_EMAIL", "patchbay@localhost")
            .current_dir(&self.workdir);
        git
    }

    /// Runs `git <args>` in the shadow repo and returns its stdout.
    fn shadow_git(&self, args: &[&str], stdin: &[u8]) -> Result<Vec<u8>, GitError> {
        // Else git can't start in it, and that would read as git missing.
        if !self.workdir.is_dir() {
            return Err(GitError::WorkdirMissing {
                path: self.workdir.clone(),
            });
        }
        checked(self.git().args(args), &args.join(" "), stdin)
    }

    /// Like [`Self::shadow_git`], as one trimmed line.
    fn shadow_line(&self, args: &[&str]) -> Result<String, GitError> {
        let stdout = self.shadow_git(args, &[])?;
        Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
    }

    /// Every restore point with its number, in no particular order.
    fn points(&self) -> Result<Vec<(u64, RestorePoint)>, GitError> {
        let refs = self.shadow_line(&[
            "for-each-ref",
            "--format=%(refname) %(objectname) %(tree)",
            RESTORE_REFS,
        ])?;
        let points = refs
            .lines()
            .filter_map(|line| {
                let mut fields = line.split(' ');
                let n = fields.next()?.strip_prefix(RESTORE_REFS)?.parse().ok()?;
                let point = RestorePoint {
                    commit: CommitSha::new(fields.next()?),
                    tree: TreeSha::new(fields.next()?),
                };
                Some((n, point))
            })
            .collect();
        Ok(points)
    }

    /// The latest restore point and its number.
    fn latest(&self) -> Result<Option<(u64, RestorePoint)>, GitError> {
        Ok(self.points()?.into_iter().max_by_key(|(n, _)| *n))
    }

    /// What restore points leave out besides ignored files and handoffs, relative to
    /// the workdir, as git prints them: files over the size limit that the user's repo
    /// doesn't track (a large file the user committed is still recorded), and nested
    /// repos without a commit, which git can't add.
    fn left_out(&self) -> Result<Vec<Vec<u8>>, GitError> {
        let candidates = self.shadow_git(
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
            &[],
        )?;
        let mut left_out: Vec<Vec<u8>> = nul_separated(&candidates)
            .filter(|path| self.is_unborn_repo(path))
            .map(<[u8]>::to_vec)
            .collect();
        let large: Vec<&[u8]> = nul_separated(&candidates)
            .filter(|path| self.is_large(path))
            .collect();
        if large.is_empty() {
            return Ok(left_out);
        }
        let tracked = tracked_by_user_repo(&self.workdir)?;
        left_out.extend(
            large
                .into_iter()
                .filter(|path| !tracked.contains(*path))
                .map(<[u8]>::to_vec),
        );
        Ok(left_out)
    }

    /// Drops `paths`, and everything under them, from the index at `index`, or from
    /// the shadow repo's own index. `--force`: a file recorded small that has since
    /// grown differs from both its staged and its committed copy.
    fn forget(&self, index: Option<&Path>, paths: &[Vec<u8>]) -> Result<(), GitError> {
        let mut rm = self.git();
        if let Some(index) = index {
            rm.env("GIT_INDEX_FILE", index);
        }
        rm.args([
            "rm",
            "-r",
            "--quiet",
            "--cached",
            "--force",
            "--ignore-unmatch",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ]);
        checked(&mut rm, "rm --cached", &pathspecs(b"", paths, ":(literal)"))?;
        Ok(())
    }

    /// Records the workdir as a restore point, and returns what it left out too.
    fn record(&self) -> Result<(RestorePoint, Vec<Vec<u8>>), GitError> {
        // Left-out paths leave the shadow index too, so the tree never holds a stale
        // copy and a restore, which removes what the index has, leaves them be.
        let left_out = self.left_out()?;
        if !left_out.is_empty() {
            self.forget(None, &left_out)?;
        }
        self.shadow_git(
            &[
                "add",
                "--all",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            &pathspecs(b".\0", &left_out, ":(exclude,literal)"),
        )?;
        let tree = TreeSha::new(self.shadow_line(&["write-tree"])?);

        let latest = self.latest()?;
        if let Some((_, point)) = &latest
            && point.tree == tree
        {
            return Ok((point.clone(), left_out));
        }
        let mut commit_tree = vec!["commit-tree", "--no-gpg-sign", "-m", "Restore point"];
        if let Some((_, parent)) = &latest {
            commit_tree.extend(["-p", parent.commit.as_str()]);
        }
        commit_tree.push(tree.as_str());
        let commit = CommitSha::new(self.shadow_line(&commit_tree)?);
        let n = latest.map_or(1, |(n, _)| n + 1);
        // The empty old value makes git refuse if the ref exists: two calls racing
        // can't overwrite each other's restore point.
        self.shadow_git(
            &[
                "update-ref",
                &format!("{RESTORE_REFS}{n}"),
                commit.as_str(),
                "",
            ],
            &[],
        )?;
        Ok((RestorePoint { commit, tree }, left_out))
    }

    /// `tree` without `paths`, so a restore leaves what the workdir's restore points
    /// leave out alone, also where `tree` held it, e.g. a file recorded while it was small.
    fn without(&self, tree: &TreeSha, paths: &[Vec<u8>]) -> Result<TreeSha, GitError> {
        if paths.is_empty() {
            return Ok(tree.clone());
        }
        let index = self.shadow.join("restore-index");
        let mut read_tree = self.git();
        read_tree
            .env("GIT_INDEX_FILE", &index)
            .args(["read-tree", tree.as_str()]);
        checked(&mut read_tree, "read-tree", &[])?;
        self.forget(Some(&index), paths)?;
        let mut write_tree = self.git();
        write_tree.env("GIT_INDEX_FILE", &index).arg("write-tree");
        let written = checked(&mut write_tree, "write-tree", &[])?;
        // Best effort: the next restore's `read-tree` overwrites it anyway.
        let _ = fs::remove_file(&index);
        Ok(TreeSha::new(
            String::from_utf8_lossy(&written).trim().to_owned(),
        ))
    }

    /// Fails with [`GitError::RestorePointIncomplete`] unless every object of `point`'s
    /// tree is there, so a restore never stops halfway through the workdir.
    fn check_complete(&self, point: &RestorePoint) -> Result<(), GitError> {
        let incomplete = |missing: String| GitError::RestorePointIncomplete {
            commit: point.commit.as_str().to_owned(),
            missing,
        };
        let output = run(
            self.git().args([
                "rev-list",
                "--objects",
                "--missing=print",
                point.tree.as_str(),
            ]),
            &[],
        )?;
        if !output.status.success() {
            return Err(incomplete(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            ));
        }
        let listed = String::from_utf8_lossy(&output.stdout);
        let missing: Vec<&str> = listed
            .lines()
            .filter_map(|line| line.strip_prefix('?'))
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(incomplete(missing.join(" ")))
        }
    }

    /// Whether `path` is a nested repo without a commit; git lists a nested repo as `<path>/`.
    fn is_unborn_repo(&self, path: &[u8]) -> bool {
        if !path.ends_with(b"/") {
            return false;
        }
        let repo = self.workdir.join(OsStr::from_bytes(path));
        if fs::symlink_metadata(repo.join(".git")).is_err() {
            return false;
        }
        let mut head = caller_free_git();
        head.current_dir(&repo)
            .args(["rev-parse", "--verify", "--quiet", "HEAD"]);
        run(&mut head, &[]).is_ok_and(|output| !output.status.success())
    }

    /// Whether `path` is a regular file over the size limit.
    fn is_large(&self, path: &[u8]) -> bool {
        fs::symlink_metadata(self.workdir.join(OsStr::from_bytes(path)))
            .is_ok_and(|meta| meta.is_file() && meta.len() > self.size_limit)
    }
}

impl RestorePoints for ShadowRepo {
    fn snapshot(&self) -> Result<RestorePoint, GitError> {
        self.record().map(|(point, _)| point)
    }

    fn restore(&self, to: &RestorePoint) -> Result<RestorePoint, GitError> {
        let (replaced, left_out) = self.record()?;
        self.check_complete(to)?;
        // The index now matches `replaced`, so git removes exactly the files `replaced`
        // has and `to` lacks: left-out files are never in the index and stay.
        let target = self.without(&to.tree, &left_out)?;
        self.shadow_git(&["read-tree", "-u", "--reset", target.as_str()], &[])?;
        Ok(replaced)
    }

    fn diff_stat(&self, a: &RestorePoint, b: &RestorePoint) -> Result<Vec<FileStat>, GitError> {
        let numstat = self.shadow_git(
            &[
                "diff-tree",
                "-r",
                "-z",
                "--numstat",
                "--no-renames",
                a.tree.as_str(),
                b.tree.as_str(),
            ],
            &[],
        )?;
        Ok(nul_separated(&numstat).filter_map(file_stat).collect())
    }

    fn restore_point(&self, commit: &str) -> Result<RestorePoint, GitError> {
        self.points()?
            .into_iter()
            .map(|(_, point)| point)
            .find(|point| point.commit.as_str() == commit)
            .ok_or_else(|| GitError::UnknownRestorePoint {
                commit: commit.to_owned(),
            })
    }
}

/// `git`, cleared of the caller's [`CALLER_GIT_ENV`].
fn caller_free_git() -> Command {
    let mut git = Command::new("git");
    for var in CALLER_GIT_ENV {
        git.env_remove(var);
    }
    git
}

/// Runs `git`, returning its stdout, or [`GitError::Failed`] naming `what` ran.
fn checked(git: &mut Command, what: &str, stdin: &[u8]) -> Result<Vec<u8>, GitError> {
    let output = run(git, stdin)?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(GitError::Failed {
            command: what.to_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

/// Points the shadow repo's object lookups at `objects` as well as its own.
fn write_alternates(shadow: &Path, objects: &Path) -> Result<(), GitError> {
    let path = shadow.join("objects").join("info").join("alternates");
    let mut line = objects.as_os_str().as_encoded_bytes().to_vec();
    line.push(b'\n');
    fs::write(&path, line).map_err(|source| GitError::Alternates { path, source })
}

/// The files the repo around `workdir` tracks, relative to `workdir`; none outside a repo.
/// Read-only: optional locks are off, so git doesn't refresh the user's index either.
fn tracked_by_user_repo(workdir: &Path) -> Result<HashSet<Vec<u8>>, GitError> {
    let user_git = || {
        let mut git = caller_free_git();
        git.env("GIT_OPTIONAL_LOCKS", "0").current_dir(workdir);
        git
    };
    let inside = run(user_git().args(["rev-parse", "--is-inside-work-tree"]), &[])?;
    if !inside.status.success() || inside.stdout.trim_ascii() != b"true" {
        return Ok(HashSet::new());
    }
    let tracked = checked(user_git().args(["ls-files", "-z"]), "ls-files -z", &[])?;
    Ok(nul_separated(&tracked).map(<[u8]>::to_vec).collect())
}

/// One `added<TAB>removed<TAB>path` line of `--numstat -z`; git prints `-` counts for binary files.
fn file_stat(line: &[u8]) -> Option<FileStat> {
    let mut fields = line.splitn(3, |&b| b == b'\t');
    let count = |field: &[u8]| std::str::from_utf8(field).ok()?.parse().ok();
    let added = count(fields.next()?);
    let removed = count(fields.next()?);
    let path = PathBuf::from(OsStr::from_bytes(fields.next()?));
    Some(FileStat {
        path,
        added,
        removed,
    })
}

/// The entries of git's `-z` output.
fn nul_separated(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output.split(|&b| b == 0).filter(|entry| !entry.is_empty())
}

/// `first`, then each path behind `magic`, NUL-separated for `--pathspec-file-nul`.
fn pathspecs(first: &[u8], paths: &[Vec<u8>], magic: &str) -> Vec<u8> {
    let mut specs = first.to_vec();
    for path in paths {
        specs.extend_from_slice(magic.as_bytes());
        specs.extend_from_slice(path);
        specs.push(0);
    }
    specs
}
