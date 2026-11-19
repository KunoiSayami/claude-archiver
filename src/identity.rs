//! Decides which repository a project belongs to (feature `upstream`), so the
//! upstream server can tell "same project on another machine" from "same path,
//! different repository". Identity = the repository's root commit hash: it is
//! the same in every clone, fork and worktree, whatever the path or host.

use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoIdentity {
    pub repo_id: String,
    /// `origin` URL with credentials removed; only a label.
    pub remote: Option<String>,
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Identity of the repository containing `dir`, or `None` when it cannot be
/// determined reliably: the path no longer exists, it is not a git repository,
/// there are no commits, or the clone is shallow (its "root" is then just where
/// the history was cut, which differs per clone).
pub fn detect(dir: &Path) -> Option<RepoIdentity> {
    if !dir.is_dir() {
        return None;
    }
    if git(dir, &["rev-parse", "--is-shallow-repository"])? == "true" {
        return None;
    }
    // A repository can have several root commits (merged histories); the
    // smallest hash is a deterministic pick.
    let roots = git(dir, &["rev-list", "--max-parents=0", "HEAD"])?;
    let repo_id = roots
        .lines()
        .map(str::trim)
        .filter(|l| is_commit_hash(l))
        .min()?;
    let remote = git(dir, &["config", "--get", "remote.origin.url"])
        .filter(|u| !u.is_empty())
        .map(|u| strip_credentials(&u));
    Some(RepoIdentity {
        repo_id: repo_id.to_string(),
        remote,
    })
}

/// SHA-1 (40) or SHA-256 (64) object names, lowercase hex.
pub fn is_commit_hash(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `https://user:token@host/x.git` -> `https://host/x.git`. A remote URL is sent
/// to another machine and stored there, so a token must never go along.
/// (scp-style `git@host:path` has no secret in it and is left alone.)
pub fn strip_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    format!("{scheme}://{host}{path}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_userinfo() {
        assert_eq!(
            strip_credentials("https://me:tok@github.com/o/r.git"),
            "https://github.com/o/r.git"
        );
        assert_eq!(
            strip_credentials("https://tok@github.com"),
            "https://github.com"
        );
        assert_eq!(
            strip_credentials("ssh://git@host:22/o/r"),
            "ssh://host:22/o/r"
        );
        assert_eq!(
            strip_credentials("git@github.com:o/r.git"),
            "git@github.com:o/r.git"
        );
        assert_eq!(strip_credentials("/srv/repo"), "/srv/repo");
        // an '@' in the path is not userinfo
        assert_eq!(
            strip_credentials("https://host/a@b/r"),
            "https://host/a@b/r"
        );
    }

    #[test]
    fn commit_hash_shape() {
        assert!(is_commit_hash(&"a1".repeat(20)));
        assert!(is_commit_hash(&"0".repeat(64)));
        assert!(!is_commit_hash(&"A1".repeat(20)));
        assert!(!is_commit_hash("abc"));
    }
}
