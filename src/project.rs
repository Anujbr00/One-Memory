//! Which project a session belongs to, and whether it may be stored at all.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use glob::{MatchOptions, Pattern};

use crate::paths::{self, Env};

/// `privacy.exclude_projects`, ready to match.
pub struct Excluder {
    patterns: Vec<Pattern>,
}

impl Excluder {
    /// Bad patterns are errors: a typo must not let a private project in.
    pub fn new(raw: &[String], env: Env) -> Result<Excluder> {
        let patterns = raw
            .iter()
            .map(|raw| {
                let expanded = paths::expand(raw, env, true)?.with_context(|| {
                    format!("privacy.exclude_projects entry {raw:?} uses an unset variable")
                })?;
                // `dir/**` means the directory too; matching ancestors covers
                // everything inside it.
                let mut pattern = expanded.trim_end_matches('/');
                while let Some(shorter) = pattern.strip_suffix("/**") {
                    pattern = shorter.trim_end_matches('/');
                }
                ensure!(
                    pattern.starts_with('/') || pattern.starts_with("**"),
                    "privacy.exclude_projects entry {raw:?} must be an absolute path or start with **"
                );
                Pattern::new(pattern)
                    .with_context(|| format!("bad privacy.exclude_projects entry {raw:?}"))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Excluder { patterns })
    }

    /// Whether `dir`, or a directory it is in, matches. Symlinks are followed
    /// as well, so a link into an excluded project is excluded too.
    pub fn excludes(&self, dir: &Path) -> bool {
        if self.patterns.is_empty() {
            return false;
        }
        let options = MatchOptions {
            require_literal_separator: true,
            ..MatchOptions::new()
        };
        let resolved = fs::canonicalize(dir).ok();
        std::iter::once(dir)
            .chain(resolved.as_deref())
            .flat_map(Path::ancestors)
            .any(|dir| {
                self.patterns
                    .iter()
                    .any(|pattern| pattern.matches_path_with(dir, options))
            })
    }
}

/// The root of the repository `cwd` is in, else `cwd` itself. Only looks for
/// `.git`; nothing inside it is read, as remote URLs there can hold tokens.
///
/// A `.git` file marks a worktree or submodule: inside a bigger repository
/// those belong to it. `home` and `/` never count as repositories, so dotfiles
/// kept in git don't swallow every project.
pub fn repo_root(cwd: &Path, home: Option<&Path>) -> PathBuf {
    let mut pointer = None;
    for dir in cwd.ancestors() {
        if dir.parent().is_none() || (Some(dir) == home && dir != cwd) {
            break;
        }
        match fs::metadata(dir.join(".git")) {
            Ok(meta) if meta.is_dir() => return dir.to_path_buf(),
            Ok(_) => pointer = pointer.or(Some(dir)),
            Err(_) => {}
        }
    }
    pointer.unwrap_or(cwd).to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        (name == "HOME").then(|| "/home/u".to_string())
    }

    #[test]
    fn excludes_directories_and_everything_in_them() {
        let excluder = Excluder::new(
            &[
                "~/clients/acme/**".to_string(),
                "/srv/*/private".to_string(),
                "**/secret".to_string(),
            ],
            &env,
        )
        .unwrap();
        for dir in [
            "/home/u/clients/acme",
            "/home/u/clients/acme/api/src",
            "/srv/a/private",
            "/srv/a/private/x",
            "/home/u/code/secret",
        ] {
            assert!(excluder.excludes(Path::new(dir)), "{dir}");
        }
        for dir in [
            "/home/u/clients",
            "/home/u/clients/acme-2",
            "/srv/a/b/private",
            "/home/u/code/secrets",
        ] {
            assert!(!excluder.excludes(Path::new(dir)), "{dir}");
        }
    }

    #[test]
    fn rejects_patterns_that_could_never_match() {
        for bad in ["clients/acme", "${UNSET}/x", "/a/[", "/**"] {
            assert!(Excluder::new(&[bad.to_string()], &env).is_err(), "{bad}");
        }
    }

    #[test]
    fn symlinks_into_excluded_projects_are_excluded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("private")).unwrap();
        std::os::unix::fs::symlink(root.join("private"), root.join("link")).unwrap();
        let pattern = format!("{}/private", root.display());
        let excluder = Excluder::new(&[pattern], &env).unwrap();
        assert!(excluder.excludes(&root.join("link")));
    }

    #[test]
    fn finds_the_repository_root() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let repo = home.join("code/app");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("src/deep")).unwrap();
        let worktree = repo.join(".claude/worktrees/agent-1");
        fs::create_dir_all(&worktree).unwrap();
        fs::write(worktree.join(".git"), "gitdir: elsewhere").unwrap();
        // Dotfiles in git must not turn every directory into one project.
        fs::create_dir(home.join(".git")).unwrap();
        fs::create_dir_all(home.join("notes")).unwrap();

        let root = |cwd: &Path| repo_root(cwd, Some(home));
        assert_eq!(root(&repo), repo);
        assert_eq!(root(&repo.join("src/deep")), repo);
        assert_eq!(root(&worktree), repo);
        // A directory that no longer exists still finds its repository.
        assert_eq!(root(&repo.join("gone/dir")), repo);
        assert_eq!(root(&home.join("notes")), home.join("notes"));
        assert_eq!(root(home), home);
    }
}
