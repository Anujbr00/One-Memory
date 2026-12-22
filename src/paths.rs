//! Where memoryd keeps its files, and how registry paths are expanded.

use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

/// Environment lookup, injected so tests never mutate the process environment.
pub type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The real environment. Empty values count as unset, as XDG requires.
pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

pub fn home(env: Env) -> Result<PathBuf> {
    env("HOME").map(PathBuf::from).context("HOME is not set")
}

/// `$XDG_CONFIG_HOME/memoryd`, normally `~/.config/memoryd`.
pub fn config_dir(env: Env) -> Result<PathBuf> {
    xdg_dir(env, "XDG_CONFIG_HOME", ".config")
}

/// `$XDG_DATA_HOME/memoryd`, normally `~/.local/share/memoryd`.
pub fn data_dir(env: Env) -> Result<PathBuf> {
    xdg_dir(env, "XDG_DATA_HOME", ".local/share")
}

fn xdg_dir(env: Env, var: &str, fallback: &str) -> Result<PathBuf> {
    // The XDG spec says relative values must be ignored.
    let base = match env(var).map(PathBuf::from).filter(|p| p.is_absolute()) {
        Some(dir) => dir,
        None => home(env)?.join(fallback),
    };
    Ok(base.join("memoryd"))
}

/// Expands a leading `~` and `${VAR}` / `${VAR:-default}` references.
///
/// Returns `Ok(None)` when a variable without a default is unset, so the caller
/// can skip that pattern. With `escape`, substituted values are glob-escaped:
/// a directory literally named `[old]` must not turn into a character class.
pub fn expand(input: &str, env: Env, escape: bool) -> Result<Option<String>> {
    let quote = |value: String| {
        if escape {
            glob::Pattern::escape(&value)
        } else {
            value
        }
    };
    let (mut out, mut rest) = match input.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            let Some(home) = env("HOME") else {
                return Ok(None);
            };
            (quote(home), rest)
        }
        _ => (String::new(), input),
    };

    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let body = &rest[start + 2..];
        let end = closing_brace(body).with_context(|| format!("unclosed `${{` in {input:?}"))?;
        let (name, default) = match body[..end].split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (&body[..end], None),
        };
        ensure!(
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "bad variable name {name:?} in {input:?}"
        );
        match (env(name).filter(|v| !v.is_empty()), default) {
            (Some(value), _) => out.push_str(&quote(value)),
            (None, Some(default)) => match expand(default, env, escape)? {
                Some(value) => out.push_str(&value),
                None => return Ok(None),
            },
            (None, None) => return Ok(None),
        }
        rest = &body[end + 1..];
    }
    out.push_str(rest);
    Ok(Some(out))
}

/// Byte index of the `}` closing a `${` whose body is `s`, skipping nested
/// `${...}` inside defaults.
fn closing_brace(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"${") {
            depth += 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'}' {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
        }
        i += 1;
    }
    None
}

/// Creates `dir` (and missing parents); `dir` itself is owner-only.
/// Existing directories are left as they are.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    // An empty path is the current directory, as in `--config x.toml`.
    if dir.as_os_str().is_empty() || dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        match name {
            "HOME" => Some("/home/u".into()),
            "SET" => Some("/custom".into()),
            "ODD" => Some("/tmp/[x]".into()),
            "EMPTY" => Some(String::new()),
            _ => None,
        }
    }

    fn run(input: &str) -> Option<String> {
        expand(input, &env, false).unwrap()
    }

    #[test]
    fn expands_home_and_variables() {
        assert_eq!(run("~/.codex").unwrap(), "/home/u/.codex");
        assert_eq!(run("~").unwrap(), "/home/u");
        assert_eq!(run("~other/x").unwrap(), "~other/x");
        assert_eq!(run("${SET:-~/.codex}/s").unwrap(), "/custom/s");
        assert_eq!(run("${NOPE:-~/.codex}/s").unwrap(), "/home/u/.codex/s");
        assert_eq!(run("${EMPTY:-/d}").unwrap(), "/d");
        assert_eq!(run("${NOPE:-${SET}/x}").unwrap(), "/custom/x");
        assert_eq!(run("${NOPE:-${ALSO:-~}/y}/z").unwrap(), "/home/u/y/z");
    }

    #[test]
    fn unset_variable_without_default_skips_the_pattern() {
        assert_eq!(run("${NOPE}"), None);
        assert_eq!(run("${NOPE:-${ALSO}}/x"), None);
    }

    #[test]
    fn escapes_only_substituted_values() {
        let out = expand("${ODD}/*.jsonl", &env, true).unwrap().unwrap();
        assert_eq!(out, "/tmp/[[]x[]]/*.jsonl");
    }

    #[test]
    fn rejects_malformed_references() {
        assert!(expand("${SET", &env, false).is_err());
        assert!(expand("${no-dash}", &env, false).is_err());
    }

    #[test]
    fn xdg_dirs_ignore_relative_overrides() {
        let env = |n: &str| match n {
            "HOME" => Some("/h".to_string()),
            "XDG_CONFIG_HOME" => Some("relative".to_string()),
            "XDG_DATA_HOME" => Some("/data".to_string()),
            _ => None,
        };
        assert_eq!(config_dir(&env).unwrap(), Path::new("/h/.config/memoryd"));
        assert_eq!(data_dir(&env).unwrap(), Path::new("/data/memoryd"));
    }
}
