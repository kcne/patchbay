//! Restore points (D40): a workdir recorded as commits under private refs in its own repo.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use pb_core::{CommitSha, PatchId, RunKey};
use sha2::{Digest, Sha256};

use crate::GitError;
use crate::cli::{exclude_handoffs, run};

/// Files the user's repo doesn't track are left out above this size, unless overridden.
const DEFAULT_SIZE_LIMIT: u64 = 10 * 1024 * 1024;

/// The private index in the git dir; a subfolder's has a hash after it.
pub(crate) const INDEX: &str = "patchbay-index";

/// Every restore point's ref starts with this, then the patch: `refs/patchbay/<patch>/`.
const RESTORE_REFS: &str = "refs/patchbay/";

/// The folder handoffs are written to, relative to the workdir; restore points leave it out (D24).
const HANDOFFS: &[u8] = b".patchbay/handoffs";

/// Variables through which the caller's environment would point git at another repo,
/// index or object store, or change how pathspecs read. Restore point commands never
/// inherit them.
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

/// The name a restore point is stored under: `refs/patchbay/<patch>/<run>/<at>`, shown by `Display`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RestorePointName {
    /// The patch whose workdir it records.
    pub patch: PatchId,
    /// The run it was taken for.
    pub run: RunKey,
    /// Which boundary of the run, or the state a restore replaced.
    pub at: RunBoundary,
}

/// A run key's segments always end in `#<n>`, so no run's folder of refs is named
/// like a leaf: a parent run's `start` and its child runs' refs can't clash.
impl fmt::Display for RestorePointName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{RESTORE_REFS}{}/{}/{}",
            self.patch,
            self.run,
            self.at.leaf()
        )
    }
}

/// Which boundary of a run, or the state a restore replaced, a restore point records.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunBoundary {
    /// Before the run's first terminal started.
    Start,
    /// When the run exited or was done.
    End,
    /// The state a restore replaced, so it can be undone.
    Replaced,
}

impl RunBoundary {
    /// The last part of the ref.
    fn leaf(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::End => "end",
            Self::Replaced => "replaced",
        }
    }
}

/// Records a workdir as restore points and puts it back (D40). One per patch workdir.
pub trait RestorePoints {
    /// Records the workdir under `name`; an identical tree gives the same commit.
    fn take(&self, name: &RestorePointName) -> Result<CommitSha, GitError>;
    /// Records the workdir under `save_as`, then makes it match `point`; returns the saved point.
    /// A `save_as` that exists keeps the point it has: a retry never overwrites the first save.
    fn restore(&self, point: &CommitSha, save_as: &RestorePointName)
    -> Result<CommitSha, GitError>;
    /// Per-file stat and unified diff from `from` to `to`; the text is cut at `cap` bytes.
    fn diff(&self, from: &CommitSha, to: &CommitSha, cap: u64) -> Result<Diff, GitError>;
    /// Like [`Self::diff`], from `from` to the workdir as it is now, untracked files
    /// included. Records nothing: no ref, and the user's index is not touched. It stages
    /// the workdir in the restore points' private index, as [`Self::take`] does, so it
    /// must not run at the same time as `take` or `restore` on the same workdir: one of
    /// them would fail on the index lock.
    fn diff_to_workdir(&self, from: &CommitSha, cap: u64) -> Result<Diff, GitError>;
}

/// Changes between two restore points.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diff {
    /// Each changed file, in path order.
    pub files: Vec<FileStat>,
    /// The changes as a unified diff; a binary file shows as "Binary files … differ".
    pub unified: String,
    /// The unified text stopped at the cap; `files` is still complete.
    pub cut: bool,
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

/// A workdir's restore points in its own repo, or in a private one outside git.
///
/// Commands use a private index of their own, kept in the git dir, so the user's index
/// is never read or written by them and stat info carries over between restore points.
/// Not safe to use from two places at once on one workdir: the patch's actor owns it.
/// Blocking, like [`crate::GitCli`].
///
/// Commits are made with a fixed identity and date (1970), so the same tree on the same
/// `HEAD` always gives the same commit.
#[derive(Debug, Clone)]
pub struct RestoreRepo {
    workdir: PathBuf,
    git_dir: PathBuf,
    index: PathBuf,
    place: Place,
    size_limit: u64,
}

/// Where a workdir's restore points live.
#[derive(Debug, Clone)]
enum Place {
    /// In the user's repo, whose work tree is at `top`. `prefix` is the workdir's path
    /// from there, ending in `/`, as `git rev-parse --show-prefix` prints it; empty at the top.
    Repo { top: PathBuf, prefix: OsString },
    /// Outside git: in the private bare repo at `git_dir`, with the workdir as its work tree.
    Private,
}

impl RestoreRepo {
    /// Opens the repo `workdir` is in, or creates/opens `private_git_dir` when it is in
    /// none or in a folder its repo ignores. Absolute paths.
    ///
    /// A patch's points stay in the repo where they started: once `private_git_dir` holds
    /// a repo it is used, even if the agent has since run `git init` in the workdir.
    pub fn open(workdir: &Path, private_git_dir: &Path) -> Result<Self, GitError> {
        for path in [workdir, private_git_dir] {
            if path.is_relative() {
                return Err(GitError::RelativePath {
                    path: path.to_path_buf(),
                });
            }
        }
        ensure_workdir(workdir)?;
        if private_repo_exists(private_git_dir)? {
            return Ok(Self::in_private_repo(workdir, private_git_dir));
        }
        if let Some(points) = Self::in_repo(workdir)? {
            return Ok(points);
        }
        create_private_repo(private_git_dir)?;
        Ok(Self::in_private_repo(workdir, private_git_dir))
    }

    /// The user's repo around `workdir`; none when it is in no repo, or in a folder
    /// its repo ignores, where `add` would refuse every file.
    fn in_repo(workdir: &Path) -> Result<Option<Self>, GitError> {
        let mut inside = user_git(workdir);
        inside.args(["rev-parse", "--is-inside-work-tree"]);
        let inside = run(&mut inside, &[])?;
        if !inside.status.success() || inside.stdout.trim_ascii() != b"true" {
            return Ok(None);
        }
        let ask = |args: &[&str]| -> Result<Vec<u8>, GitError> {
            let mut stdout = checked(user_git(workdir).args(args), &args.join(" "), &[])?;
            // One line; only the newline goes, a path may end in spaces.
            if stdout.last() == Some(&b'\n') {
                stdout.pop();
            }
            Ok(stdout)
        };
        let path = |bytes: Vec<u8>| PathBuf::from(OsString::from_vec(bytes));
        let common_dir = path(ask(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
        ])?);
        // Per worktree, so worktrees of one repo don't share it.
        let own_git_dir = path(ask(&["rev-parse", "--path-format=absolute", "--git-dir"])?);
        let top = path(ask(&["rev-parse", "--show-toplevel"])?);
        let prefix = OsString::from_vec(ask(&["rev-parse", "--show-prefix"])?);
        if !prefix.is_empty() && is_ignored(&top, &prefix)? {
            return Ok(None);
        }
        // Per subfolder too: a restore resets the whole index it uses.
        let index = if prefix.is_empty() {
            own_git_dir.join(INDEX)
        } else {
            let digest = Sha256::digest(prefix.as_bytes());
            let hash: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
            own_git_dir.join(format!("{INDEX}-{hash}"))
        };
        Ok(Some(Self {
            workdir: workdir.to_path_buf(),
            git_dir: common_dir,
            index,
            place: Place::Repo { top, prefix },
            size_limit: DEFAULT_SIZE_LIMIT,
        }))
    }

    /// The private repo at `git_dir`, which exists.
    fn in_private_repo(workdir: &Path, git_dir: &Path) -> Self {
        Self {
            workdir: workdir.to_path_buf(),
            git_dir: git_dir.to_path_buf(),
            index: git_dir.join("index"),
            place: Place::Private,
            size_limit: DEFAULT_SIZE_LIMIT,
        }
    }

    /// Overrides the limit above which a file the user's repo doesn't track is left out.
    pub fn with_size_limit(self, bytes: u64) -> Self {
        Self {
            size_limit: bytes,
            ..self
        }
    }

    /// The git dir holding the refs (the common dir for a worktree): what removal is keyed by.
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }
}

impl RestoreRepo {
    /// `git` on the workdir with the private index, a fixed identity and date, and the
    /// workdir as cwd: pathspecs and listed paths are relative to it.
    fn git(&self) -> Command {
        let mut git = isolated_git();
        if let Place::Private = self.place {
            git.env("GIT_DIR", &self.git_dir)
                .env("GIT_WORK_TREE", &self.workdir);
        }
        git.env("GIT_INDEX_FILE", &self.index)
            .env("GIT_AUTHOR_NAME", "Patchbay")
            .env("GIT_AUTHOR_EMAIL", "patchbay@localhost")
            .env("GIT_AUTHOR_DATE", "@0 +0000")
            .env("GIT_COMMITTER_NAME", "Patchbay")
            .env("GIT_COMMITTER_EMAIL", "patchbay@localhost")
            .env("GIT_COMMITTER_DATE", "@0 +0000")
            .current_dir(&self.workdir);
        git
    }

    /// Runs `git <args>` on the workdir and returns its stdout.
    fn workdir_git<S: AsRef<OsStr>>(&self, args: &[S], stdin: &[u8]) -> Result<Vec<u8>, GitError> {
        ensure_workdir(&self.workdir)?;
        checked(self.git().args(args), &describe(args), stdin)
    }

    /// Like [`Self::workdir_git`], as one trimmed line.
    fn workdir_line<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<String, GitError> {
        let stdout = self.workdir_git(args, &[])?;
        Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
    }

    /// Runs `git <args>` on the repo's objects and refs alone, so it works without the workdir.
    fn repo_git(&self, args: &[&str]) -> Result<Vec<u8>, GitError> {
        checked(repo_git(&self.git_dir).args(args), &args.join(" "), &[])
    }

    /// The workdir's path from the repo's top; empty at the top and outside git.
    fn prefix(&self) -> &OsStr {
        match &self.place {
            Place::Repo { prefix, .. } => prefix,
            Place::Private => OsStr::new(""),
        }
    }

    /// Records the workdir under `name`; returns the commit and what it left out.
    fn record(&self, name: &RestorePointName) -> Result<(CommitSha, Vec<Vec<u8>>), GitError> {
        let (commit, left_out) = self.commit_workdir()?;
        self.workdir_git(&["update-ref", &name.to_string(), commit.as_str()], &[])?;
        Ok((commit, left_out))
    }

    /// The commit of the workdir now, under no name; returns it and what it left out.
    fn commit_workdir(&self) -> Result<(CommitSha, Vec<Vec<u8>>), GitError> {
        let (tree, left_out) = self.stage_workdir()?;
        let mut commit_tree = vec!["commit-tree", "--no-gpg-sign", "-m", "Restore point"];
        let head = self.head()?;
        if let Some(head) = &head {
            commit_tree.extend(["-p", head.as_str()]);
        }
        commit_tree.push(&tree);
        let commit = CommitSha::new(self.workdir_line(&commit_tree)?);
        Ok((commit, left_out))
    }

    /// The tree of the workdir now, written to the object store under no commit or name;
    /// returns it and what it left out. Only the private index changes, and only in its
    /// stat cache: the same files give the same tree, so a restore point taken after
    /// this gets the commit it would have without it.
    fn stage_workdir(&self) -> Result<(String, Vec<Vec<u8>>), GitError> {
        // Left-out paths leave the private index too, so the tree never holds a stale
        // copy and a restore, which removes what the index has, leaves them be.
        if !self.index.exists() {
            self.seed_index()?;
        }
        let left_out = self.left_out()?;
        let mut specs = b".\0".to_vec();
        specs.extend(pathspecs(b"", &left_out, ":(exclude,literal)"));
        self.workdir_git(
            &[
                "add",
                "--all",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            &specs,
        )?;
        // Handoffs leave after the add, not by an exclude pathspec: `add` fails on one
        // naming an ignored path, as they are in a worktree, and a `dir` workdir's repo
        // may not ignore them; the user's exclude file is not ours to write.
        let mut forgotten = left_out.clone();
        forgotten.push(HANDOFFS.to_vec());
        self.forget(&self.index, &forgotten)?;
        let tree = self.write_tree()?;
        Ok((tree, left_out))
    }

    /// Per-file stats and the cut unified diff between two trees or commits in the repo.
    fn diff_between(&self, from: &str, to: &str, cap: u64) -> Result<Diff, GitError> {
        let numstat = self.repo_git(&[
            "diff-tree",
            "-r",
            "-z",
            "--numstat",
            "--no-renames",
            "--end-of-options",
            from,
            to,
        ])?;
        let unified = self.repo_git(&[
            "diff-tree",
            "-r",
            "-p",
            "--no-renames",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--end-of-options",
            from,
            to,
        ])?;
        let (unified, cut) = cut_at_line(&String::from_utf8_lossy(&unified), cap);
        Ok(Diff {
            files: nul_separated(&numstat).filter_map(file_stat).collect(),
            unified,
            cut,
        })
    }

    /// The commit `name` points at, if the ref exists.
    fn point(&self, name: &RestorePointName) -> Result<Option<CommitSha>, GitError> {
        ensure_workdir(&self.workdir)?;
        let spec = format!("{name}^{{commit}}");
        let output = run(
            self.git().args(["rev-parse", "--verify", "--quiet", &spec]),
            &[],
        )?;
        Ok(output
            .status
            .success()
            .then(|| CommitSha::new(String::from_utf8_lossy(&output.stdout).trim().to_owned())))
    }

    /// Fills a new private index with the workdir's part of `HEAD`, so `add --all`
    /// keeps recording a file the user's repo tracks even once `.gitignore` matches it.
    /// Nothing to seed from when `HEAD` is unborn, lacks the subfolder, or outside git.
    fn seed_index(&self) -> Result<(), GitError> {
        let Some(head) = self.head()? else {
            return Ok(());
        };
        let prefix = self.prefix();
        // `<head>:<prefix>` names the subfolder's tree; `<head>:` alone would take a
        // following `^{tree}` as a path.
        let mut spec = OsString::from(head);
        if prefix.is_empty() {
            spec.push("^{tree}");
        } else {
            spec.push(":");
            spec.push(prefix);
        }
        let mut verify = self.git();
        verify.args(["rev-parse", "--verify", "--quiet"]).arg(spec);
        let verified = run(&mut verify, &[])?;
        if !verified.status.success() {
            return Ok(());
        }
        let tree = String::from_utf8_lossy(&verified.stdout).trim().to_owned();
        // The index holds paths from the repo's top, as `write-tree --prefix` reads them.
        let mut read_tree = self.git();
        read_tree.arg("read-tree");
        if !prefix.is_empty() {
            let mut arg = OsString::from("--prefix=");
            arg.push(prefix);
            read_tree.arg(arg);
        }
        read_tree.arg(tree);
        checked(&mut read_tree, "read-tree HEAD", &[])?;
        Ok(())
    }

    /// The workdir's tree from the private index.
    fn write_tree(&self) -> Result<String, GitError> {
        let prefix = self.prefix();
        if prefix.is_empty() {
            return self.workdir_line(&["write-tree"]);
        }
        // `write-tree --prefix` fails on an empty index; an empty subfolder is an empty tree.
        if self
            .workdir_git(&["ls-files", "-z", "--cached"], &[])?
            .is_empty()
        {
            return self.workdir_line(&["mktree"]);
        }
        let mut arg = OsString::from("--prefix=");
        arg.push(prefix);
        self.workdir_line(&[OsStr::new("write-tree"), &arg])
    }

    /// The commit `HEAD` is on, recorded as a restore point's parent; none when unborn or outside git.
    fn head(&self) -> Result<Option<String>, GitError> {
        if let Place::Private = self.place {
            return Ok(None);
        }
        ensure_workdir(&self.workdir)?;
        let output = run(
            self.git()
                .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]),
            &[],
        )?;
        Ok(output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()))
    }

    /// What restore points leave out besides ignored files and handoffs, relative to
    /// the workdir, as git prints them: files over the size limit that the user's repo
    /// doesn't track (a large file the user committed is still recorded), and nested
    /// repos without a commit, which git can't add.
    fn left_out(&self) -> Result<Vec<Vec<u8>>, GitError> {
        let candidates = self.workdir_git(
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
        let tracked = self.tracked_by_user_repo()?;
        left_out.extend(
            large
                .into_iter()
                .filter(|path| !tracked.contains(*path))
                .map(<[u8]>::to_vec),
        );
        Ok(left_out)
    }

    /// The files the user's index tracks, relative to the workdir; none outside git.
    /// Read-only: optional locks are off, so git doesn't refresh the user's index either.
    fn tracked_by_user_repo(&self) -> Result<HashSet<Vec<u8>>, GitError> {
        if let Place::Private = self.place {
            return Ok(HashSet::new());
        }
        let tracked = checked(
            user_git(&self.workdir).args(["ls-files", "-z"]),
            "ls-files -z",
            &[],
        )?;
        Ok(nul_separated(&tracked).map(<[u8]>::to_vec).collect())
    }

    /// Drops `paths`, relative to the workdir, and everything under them, from the index
    /// at `index`. `--force`: a file recorded small that has since grown differs from
    /// both its staged and its committed copy.
    fn forget(&self, index: &Path, paths: &[Vec<u8>]) -> Result<(), GitError> {
        ensure_workdir(&self.workdir)?;
        // From the top: in a subfolder, `rm` takes the folder as a pathspec of its own
        // and refuses `--pathspec-from-file` beside it.
        let (top, prefix) = match &self.place {
            Place::Repo { top, prefix } => (top.as_path(), prefix.as_bytes()),
            Place::Private => (self.workdir.as_path(), &b""[..]),
        };
        let mut rm = self.git();
        rm.current_dir(top).env("GIT_INDEX_FILE", index).args([
            "rm",
            "-r",
            "--quiet",
            "--cached",
            "--force",
            "--ignore-unmatch",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ]);
        checked(
            &mut rm,
            "rm --cached",
            &pathspecs(prefix, paths, ":(literal)"),
        )?;
        Ok(())
    }

    /// The tree of the commit `point`, once every object under it is known to be there,
    /// so a restore never stops halfway through the workdir.
    fn complete_tree(&self, point: &CommitSha) -> Result<String, GitError> {
        let incomplete = |missing: String| GitError::RestorePointIncomplete {
            commit: point.as_str().to_owned(),
            missing,
        };
        let sha = full_sha(point)?;
        let peeled = run(
            repo_git(&self.git_dir).args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{sha}^{{commit}}^{{tree}}"),
            ]),
            &[],
        )?;
        if !peeled.status.success() {
            return Err(incomplete("no such commit".to_owned()));
        }
        let tree = String::from_utf8_lossy(&peeled.stdout).trim().to_owned();
        let output = run(
            repo_git(&self.git_dir).args(["rev-list", "--objects", "--missing=print", &tree]),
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
            Ok(tree)
        } else {
            Err(incomplete(missing.join(" ")))
        }
    }

    /// The root tree a restore resets the private index to: `tree` placed at the
    /// workdir's prefix, without `left_out`, so a restore leaves what restore points
    /// leave out alone, also where `tree` held it, e.g. a file recorded while it was small.
    fn target(&self, tree: &str, left_out: &[Vec<u8>]) -> Result<String, GitError> {
        let prefix = self.prefix();
        if prefix.is_empty() && left_out.is_empty() {
            return Ok(tree.to_owned());
        }
        let mut index = self.index.clone().into_os_string();
        index.push(".restore");
        let index = PathBuf::from(index);
        // A stale one from a crash would add its entries to the target.
        let _ = fs::remove_file(&index);
        let mut read_tree = self.git();
        read_tree.env("GIT_INDEX_FILE", &index).arg("read-tree");
        if !prefix.is_empty() {
            let mut arg = OsString::from("--prefix=");
            arg.push(prefix);
            read_tree.arg(arg);
        }
        read_tree.arg(tree);
        checked(&mut read_tree, "read-tree --prefix", &[])?;
        if !left_out.is_empty() {
            self.forget(&index, left_out)?;
        }
        let mut write_tree = self.git();
        write_tree.env("GIT_INDEX_FILE", &index).arg("write-tree");
        let written = checked(&mut write_tree, "write-tree", &[])?;
        // Best effort: the next restore removes it first anyway.
        let _ = fs::remove_file(&index);
        Ok(String::from_utf8_lossy(&written).trim().to_owned())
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
        let mut head = isolated_git();
        head.current_dir(&repo)
            .args(["rev-parse", "--verify", "--quiet", "HEAD"]);
        run(&mut head, &[]).is_ok_and(|output| !output.status.success())
    }

    /// Fails when a file a restore removed, from `removed` (NUL-separated paths from
    /// the repo's top), is still there: git only warns when it can't unlink one. A
    /// directory there now is a file the target turned into a folder. Only the exact
    /// name counts: on a case-insensitive filesystem `readme.md` also finds the
    /// `README.md` the restore wrote.
    fn check_removed(&self, removed: &[u8]) -> Result<(), GitError> {
        let prefix = self.prefix().as_bytes();
        let paths: Vec<PathBuf> = nul_separated(removed)
            .filter_map(|path| path.strip_prefix(prefix))
            .map(|path| PathBuf::from(OsStr::from_bytes(path)))
            .filter(|path| self.holds_exactly(path))
            .collect();
        if paths.is_empty() {
            Ok(())
        } else {
            Err(GitError::RestoreLeftFiles { paths })
        }
    }

    /// Whether the workdir holds a non-directory named exactly `path`, case included.
    fn holds_exactly(&self, path: &Path) -> bool {
        let full = self.workdir.join(path);
        let (Some(parent), Some(name)) = (full.parent(), full.file_name()) else {
            return false;
        };
        fs::read_dir(parent).is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                entry.file_name() == name && entry.file_type().is_ok_and(|kind| !kind.is_dir())
            })
        })
    }

    /// Whether `path` is a regular file over the size limit.
    fn is_large(&self, path: &[u8]) -> bool {
        fs::symlink_metadata(self.workdir.join(OsStr::from_bytes(path)))
            .is_ok_and(|meta| meta.is_file() && meta.len() > self.size_limit)
    }
}

impl RestorePoints for RestoreRepo {
    fn take(&self, name: &RestorePointName) -> Result<CommitSha, GitError> {
        self.record(name).map(|(commit, _)| commit)
    }

    fn restore(
        &self,
        point: &CommitSha,
        save_as: &RestorePointName,
    ) -> Result<CommitSha, GitError> {
        // A retry after a failed restore finds the workdir half restored: the first
        // saved state stays, and only the files to remove are worked out from now.
        let (now, left_out) = self.commit_workdir()?;
        let saved = match self.point(save_as)? {
            Some(first) => first,
            None => {
                self.workdir_git(&["update-ref", &save_as.to_string(), now.as_str()], &[])?;
                now.clone()
            }
        };
        let tree = self.complete_tree(point)?;
        let target = self.target(&tree, &left_out)?;
        let removed = self.repo_git(&[
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--diff-filter=D",
            &format!("{}^{{tree}}", now.as_str()),
            &target,
        ])?;
        // The private index now matches `now`, so git removes exactly the files
        // `now` has and the target lacks: left-out files are never in it and stay,
        // and so do files outside a subfolder workdir.
        self.workdir_git(&["read-tree", "-u", "--reset", &target], &[])?;
        self.check_removed(&removed)?;
        Ok(saved)
    }

    fn diff_to_workdir(&self, from: &CommitSha, cap: u64) -> Result<Diff, GitError> {
        let sha = full_sha(from)?;
        // Checked before staging, so an unknown point writes nothing and fails as
        // `restore` does, not with whatever `diff-tree` says.
        let known = run(
            repo_git(&self.git_dir).args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{sha}^{{commit}}"),
            ]),
            &[],
        )?;
        if !known.status.success() {
            return Err(GitError::RestorePointIncomplete {
                commit: sha.to_owned(),
                missing: "no such commit".to_owned(),
            });
        }
        let (tree, _) = self.stage_workdir()?;
        self.diff_between(sha, &tree, cap)
    }

    fn diff(&self, from: &CommitSha, to: &CommitSha, cap: u64) -> Result<Diff, GitError> {
        self.diff_between(full_sha(from)?, full_sha(to)?, cap)
    }
}

/// `text` kept to at most `cap` bytes, cut after a line end, never inside a character;
/// when its first line alone is over the cap, at the last character boundary below it.
/// Returns the text and whether it was cut.
pub(crate) fn cut_at_line(text: &str, cap: u64) -> (String, bool) {
    if text.len() as u64 <= cap {
        return (text.to_owned(), false);
    }
    let mut end = usize::try_from(cap).unwrap_or(usize::MAX).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let kept = &text[..end];
    let kept = match kept.rfind('\n') {
        Some(newline) => &kept[..=newline],
        None => kept,
    };
    (kept.to_owned(), true)
}

/// `point` as a full hex sha: never a name like `HEAD` that git would resolve, nor an
/// option like `--output=…` from a corrupt event log.
fn full_sha(point: &CommitSha) -> Result<&str, GitError> {
    let sha = point.as_str();
    if matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(sha)
    } else {
        Err(GitError::RestorePointIncomplete {
            commit: sha.to_owned(),
            missing: "not a full commit sha".to_owned(),
        })
    }
}

/// Deletes every ref under `refs/patchbay/<patch>/` in the repo at `git_dir`; the workdir may be gone.
/// A `git_dir` that is gone has no refs left to delete.
pub fn remove_restore_points(git_dir: &Path, patch: &PatchId) -> Result<(), GitError> {
    if git_dir.is_relative() {
        return Err(GitError::RelativePath {
            path: git_dir.to_path_buf(),
        });
    }
    if !git_dir.is_dir() {
        return Ok(());
    }
    let prefix = format!("{RESTORE_REFS}{patch}/");
    let refs = checked(
        repo_git(git_dir).args(["for-each-ref", "--format=%(refname)", &prefix]),
        "for-each-ref",
        &[],
    )?;
    let deletes: String = String::from_utf8_lossy(&refs)
        .lines()
        .map(|reference| format!("delete {reference}\n"))
        .collect();
    if deletes.is_empty() {
        return Ok(());
    }
    checked(
        repo_git(git_dir).args(["update-ref", "--stdin"]),
        "update-ref --stdin",
        deletes.as_bytes(),
    )?;
    Ok(())
}

/// Whether the folder at `prefix`, from the repo's top at `top`, is one the repo ignores.
fn is_ignored(top: &Path, prefix: &OsStr) -> Result<bool, GitError> {
    // `check-ignore` reads its argument as a pathspec and rejects `literal` magic; a
    // leading `./` keeps a name like `:scratch/` from being read as short magic.
    let mut path = OsString::from("./");
    path.push(prefix);
    let mut check = user_git(top);
    check.args(["check-ignore", "--quiet", "--"]).arg(path);
    let output = run(&mut check, &[])?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(GitError::Failed {
            command: "check-ignore".to_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        }),
    }
}

/// Whether a valid private repo is at `git_dir`. A half-made one, from a crash before
/// [`create_private_repo`] was atomic, holds no points and is removed; a broken one
/// holding points is an error, never replaced.
fn private_repo_exists(git_dir: &Path) -> Result<bool, GitError> {
    if fs::symlink_metadata(git_dir).is_err() {
        return Ok(false);
    }
    if is_valid_repo(git_dir)? {
        return Ok(true);
    }
    if holds_refs(git_dir) {
        return Err(GitError::PrivateRepoBroken {
            path: git_dir.to_path_buf(),
        });
    }
    fs::remove_dir_all(git_dir).map_err(|source| GitError::PrivateRepo {
        path: git_dir.to_path_buf(),
        source,
    })?;
    Ok(false)
}

/// Whether `git_dir` has what a repo needs and git reads it as one.
fn is_valid_repo(git_dir: &Path) -> Result<bool, GitError> {
    if !(git_dir.join("HEAD").is_file()
        && git_dir.join("objects").is_dir()
        && git_dir.join("refs").is_dir())
    {
        return Ok(false);
    }
    let output = run(repo_git(git_dir).args(["rev-parse", "--git-dir"]), &[])?;
    Ok(output.status.success())
}

/// Whether `git_dir` holds any ref, loose or packed; one that can't be read counts.
fn holds_refs(git_dir: &Path) -> bool {
    let packed = fs::metadata(git_dir.join("packed-refs")).is_ok_and(|meta| meta.len() > 0);
    packed || holds_files(&git_dir.join("refs"))
}

/// Whether there is a file anywhere under `dir`; one that can't be read counts.
fn holds_files(dir: &Path) -> bool {
    match fs::read_dir(dir) {
        Err(error) => error.kind() != io::ErrorKind::NotFound,
        Ok(entries) => entries.into_iter().any(|entry| match entry {
            Err(_) => true,
            Ok(entry) => {
                let path = entry.path();
                !path.is_dir() || holds_files(&path)
            }
        }),
    }
}

/// Creates the private bare repo at `git_dir` whole: made beside it, then renamed into
/// place, so a crash never leaves a half-made one there. If another open won the race,
/// its repo is used.
fn create_private_repo(git_dir: &Path) -> Result<(), GitError> {
    let failed = |source| GitError::PrivateRepo {
        path: git_dir.to_path_buf(),
        source,
    };
    let (Some(parent), Some(name)) = (git_dir.parent(), git_dir.file_name()) else {
        return Err(failed(io::Error::other("no parent folder")));
    };
    fs::create_dir_all(parent).map_err(failed)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let mut temp = name.to_os_string();
    temp.push(format!(".tmp-{}-{nanos}", std::process::id()));
    let temp = parent.join(temp);
    if let Err(error) = init_private_repo(&temp) {
        let _ = fs::remove_dir_all(&temp);
        return Err(error);
    }
    if let Err(source) = fs::rename(&temp, git_dir) {
        let _ = fs::remove_dir_all(&temp);
        if !is_valid_repo(git_dir)? {
            return Err(failed(source));
        }
    }
    Ok(())
}

/// `git init --bare` at `git_dir`, with the handoffs excluded.
fn init_private_repo(git_dir: &Path) -> Result<(), GitError> {
    // No templates: no sample hooks, and `info/exclude` holds only our line.
    let mut init = isolated_git();
    init.args(["init", "--quiet", "--bare", "--template="])
        .arg(git_dir);
    checked(&mut init, "init --bare", &[])?;
    exclude_handoffs(git_dir)
}

/// Fails with [`GitError::WorkdirMissing`] unless `workdir` is a folder; else git
/// can't start in it, and that would read as git missing.
fn ensure_workdir(workdir: &Path) -> Result<(), GitError> {
    if workdir.is_dir() {
        Ok(())
    } else {
        Err(GitError::WorkdirMissing {
            path: workdir.to_path_buf(),
        })
    }
}

/// `git`, cleared of the caller's [`CALLER_GIT_ENV`] and of the user's hooks and
/// line-ending config: writing a ref runs no `reference-transaction` hook, and blobs
/// are the files' exact bytes, so a CRLF file comes back as CRLF.
fn isolated_git() -> Command {
    let mut git = Command::new("git");
    git.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.autocrlf=false",
        "-c",
        "core.safecrlf=false",
    ]);
    for var in CALLER_GIT_ENV {
        git.env_remove(var);
    }
    git
}

/// `git` on the user's repo around `workdir`, read-only: optional locks are off, so
/// git doesn't refresh the user's index.
fn user_git(workdir: &Path) -> Command {
    let mut git = isolated_git();
    git.env("GIT_OPTIONAL_LOCKS", "0").current_dir(workdir);
    git
}

/// `git` on the repo at `git_dir` alone: its objects and refs, no work tree.
fn repo_git(git_dir: &Path) -> Command {
    let mut git = isolated_git();
    git.env("GIT_DIR", git_dir).current_dir(git_dir);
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

/// The arguments, for an error message.
fn describe<S: AsRef<OsStr>>(args: &[S]) -> String {
    args.iter()
        .map(|arg| arg.as_ref().to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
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

/// Each path behind `magic` and `prefix`, NUL-separated for `--pathspec-file-nul`.
fn pathspecs(prefix: &[u8], paths: &[Vec<u8>], magic: &str) -> Vec<u8> {
    let mut specs = Vec::new();
    for path in paths {
        specs.extend_from_slice(magic.as_bytes());
        specs.extend_from_slice(prefix);
        specs.extend_from_slice(path);
        specs.push(0);
    }
    specs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(run: &str, at: RunBoundary) -> RestorePointName {
        RestorePointName {
            patch: PatchId::from_uuid(uuid::Uuid::from_u128(0xab)),
            run: run.parse().unwrap(),
            at,
        }
    }

    #[test]
    fn nested_run_keys_map_to_ref_paths() {
        let parent = name("p1/research#1", RunBoundary::End);
        let child = name("p1/research#1/reader.2#1", RunBoundary::Start);
        let replaced = name("p2/impl#3", RunBoundary::Replaced);

        let refs = [parent, child, replaced].map(|name| name.to_string());

        assert_eq!(
            refs,
            [
                "refs/patchbay/00000000-0000-0000-0000-0000000000ab/p1/research#1/end",
                "refs/patchbay/00000000-0000-0000-0000-0000000000ab/p1/research#1/reader.2#1/start",
                "refs/patchbay/00000000-0000-0000-0000-0000000000ab/p2/impl#3/replaced",
            ]
        );
    }
}
