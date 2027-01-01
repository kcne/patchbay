//! Where a patch's worktree goes by default, and which paths in it can be kept.

use std::path::{Component, Path, PathBuf};

use pb_core::PatchName;
use sha2::{Digest, Sha256};

use crate::GitError;

/// `kept` paths as plain paths inside a worktree. One that is absolute, leaves it, names
/// all of it, or goes through `.git`, `.patchbay` or `.work` is refused, in any case of
/// letters, since a disk may fold it.
pub(crate) fn kept_paths(kept: &[PathBuf]) -> Result<Vec<PathBuf>, GitError> {
    kept.iter()
        .map(|given| {
            let refused = || GitError::KeptPath {
                path: given.clone(),
            };
            let mut plain = PathBuf::new();
            for part in given.components() {
                match part {
                    Component::CurDir => {}
                    Component::Normal(name)
                        if ![".git", ".patchbay", ".work"]
                            .iter()
                            .any(|own| name.eq_ignore_ascii_case(own)) =>
                    {
                        plain.push(name);
                    }
                    _ => return Err(refused()),
                }
            }
            if plain.as_os_str().is_empty() {
                return Err(refused());
            }
            Ok(plain)
        })
        .collect()
}

/// `<app_support>/worktrees/<repo-dir>-<hash6>/<patch-name>` (D24).
///
/// `<hash6>` is the first 6 hex characters of the sha256 of `repo`'s components, so
/// two repos with the same folder name get different folders, and `/code/api/`
/// lands with `/code/api`. Pure: the caller
/// passes App Support in and canonicalizes `repo` if it needs to.
pub fn default_worktree_path(app_support: &Path, repo: &Path, patch: &PatchName) -> PathBuf {
    let repo_dir = repo
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| String::from("repo"));
    let normalized: PathBuf = repo.components().collect();
    let digest = Sha256::digest(normalized.as_os_str().as_encoded_bytes());
    let hash6: String = digest.iter().take(3).map(|b| format!("{b:02x}")).collect();
    app_support
        .join("worktrees")
        .join(format!("{repo_dir}-{hash6}"))
        .join(patch.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(n: &str) -> PatchName {
        PatchName::new(n).unwrap()
    }

    #[test]
    fn default_worktree_path_under_app_support() {
        let path = default_worktree_path(
            Path::new("/AS"),
            Path::new("/code/api"),
            &name("rate-limit"),
        );

        let rest = path.strip_prefix("/AS/worktrees").unwrap();
        let parts: Vec<_> = rest.iter().map(|p| p.to_str().unwrap()).collect();
        assert_eq!(parts.len(), 2, "{path:?}");
        assert_eq!(parts[1], "rate-limit");
        let hash = parts[0].strip_prefix("api-").unwrap();
        assert_eq!(hash.len(), 6, "{hash}");
        assert!(
            hash.chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
            "{hash}"
        );
    }

    #[test]
    fn same_dir_name_different_repos_get_different_paths() {
        let app_support = Path::new("/AS");
        let patch = name("x");

        let a = default_worktree_path(app_support, Path::new("/a/api"), &patch);
        let b = default_worktree_path(app_support, Path::new("/b/api"), &patch);
        let a_again = default_worktree_path(app_support, Path::new("/a/api"), &patch);

        assert_ne!(a, b);
        assert_eq!(a, a_again);
    }

    #[test]
    fn qa_trailing_slash_gets_the_same_path() {
        // The build notes say `/code/api` and `/code/api/` hash the same.
        let patch = name("x");

        let plain = default_worktree_path(Path::new("/AS"), Path::new("/code/api"), &patch);
        let slash = default_worktree_path(Path::new("/AS"), Path::new("/code/api/"), &patch);

        assert_eq!(plain, slash);
    }

    #[test]
    fn qa_root_repo_still_gets_a_named_folder() {
        let path = default_worktree_path(Path::new("/AS"), Path::new("/"), &name("x"));

        assert!(
            path.to_str().unwrap().starts_with("/AS/worktrees/repo-"),
            "{path:?}"
        );
        assert_eq!(path.file_name().unwrap(), "x");
    }
    #[test]
    fn qa2_dot_and_double_slash_get_the_same_path() {
        let patch = name("x");
        let plain = default_worktree_path(Path::new("/AS"), Path::new("/code/api"), &patch);

        for same in ["/code/./api", "/code//api", "/code/api/."] {
            let other = default_worktree_path(Path::new("/AS"), Path::new(same), &patch);
            assert_eq!(plain, other, "{same}");
        }
    }
}
