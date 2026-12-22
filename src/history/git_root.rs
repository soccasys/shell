//! Fast canonical directory resolution and upward `.git` repository root detection (`FR-11`).

use std::fs;
use std::path::{Path, PathBuf};

/// Canonicalize `path` (resolving symlinks) with a clean fallback if the directory was unlinked.
pub fn canonicalize_dir(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Canonical UTF-8 string representation of `path`.
pub fn canonical_dir_string(path: &Path) -> String {
    canonicalize_dir(path).to_string_lossy().into_owned()
}

/// Walk upward from canonical `cwd` looking for a `.git` directory or worktree `.git` file.
/// Performs zero subprocess invocations so prompt startup stays instant (`NFR-2`).
pub fn find_git_root(cwd: &Path) -> Option<PathBuf> {
    let canonical = canonicalize_dir(cwd);
    let mut cur = canonical.as_path();
    loop {
        let dot_git = cur.join(".git");
        if dot_git.exists() {
            return Some(cur.to_path_buf());
        }
        cur = cur.parent()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn unifies_symlinked_dirs_and_detects_git_root() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let nested = repo.join("a").join("b");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&nested).unwrap();

        let link = tmp.path().join("repo-link");
        symlink(&repo, &link).unwrap();

        assert_eq!(
            canonical_dir_string(&link.join("a").join("b")),
            canonical_dir_string(&nested)
        );
        assert_eq!(
            find_git_root(&link.join("a").join("b")).unwrap(),
            canonicalize_dir(&repo)
        );
    }
}
