//! The tool registry: which agents exist, where their sessions live and which
//! adapter reads them. Built-in entries, with the user's registry.toml on top.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::paths::{self, Env};

pub const BUILTIN: &str = include_str!("../config/registry.toml");

/// Written by `memoryd init` for the user's own changes.
pub const TEMPLATE: &str = include_str!("../config/registry.template.toml");

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub id: String,
    pub name: String,
    pub format: String,
    pub sessions: Vec<String>,
    pub exclude: Vec<String>,
    pub detect: Vec<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Registry {
    pub tools: Vec<Tool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryFile {
    version: Option<u32>,
    #[serde(default, rename = "tool")]
    tools: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    name: Option<String>,
    format: Option<String>,
    sessions: Option<Vec<String>>,
    exclude: Option<Vec<String>>,
    detect: Option<Vec<String>>,
    enabled: Option<bool>,
}

impl Registry {
    pub fn builtin() -> Result<Registry> {
        let mut registry = Registry { tools: Vec::new() };
        registry.apply(BUILTIN).context("built-in registry")?;
        Ok(registry)
    }

    /// The built-in registry with `user_file` applied on top, if it exists.
    pub fn load(user_file: &Path) -> Result<Registry> {
        let mut registry = Self::builtin()?;
        match fs::read_to_string(user_file) {
            Ok(text) => registry
                .apply(&text)
                .with_context(|| format!("in {}", user_file.display()))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e).with_context(|| format!("reading {}", user_file.display()));
            }
        }
        Ok(registry)
    }

    pub fn get(&self, id: &str) -> Option<&Tool> {
        self.tools.iter().find(|tool| tool.id == id)
    }

    /// The environment variables that session paths depend on, `HOME` included.
    pub fn variables(&self) -> BTreeSet<String> {
        let mut names = BTreeSet::from(["HOME".to_string()]);
        for raw in self.tools.iter().flat_map(|tool| &tool.sessions) {
            for rest in raw.split("${").skip(1) {
                let name = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                names.insert(name);
            }
        }
        names
    }

    /// Merges one registry file: known ids are changed key by key, new ids are
    /// appended.
    fn apply(&mut self, text: &str) -> Result<()> {
        let file: RegistryFile = toml::from_str(text)?;
        if let Some(version) = file.version {
            ensure!(version == 1, "unsupported registry version {version}");
        }
        let mut seen = HashSet::new();
        for entry in file.tools {
            let id = entry.id.clone();
            ensure!(seen.insert(id.clone()), "tool {id:?} is listed twice");
            let index = match self.tools.iter().position(|tool| tool.id == id) {
                Some(index) => {
                    self.tools[index].update(entry);
                    index
                }
                None => {
                    self.tools.push(Tool::new(entry)?);
                    self.tools.len() - 1
                }
            };
            self.tools[index]
                .validate()
                .with_context(|| format!("tool {id:?}"))?;
        }
        Ok(())
    }
}

impl Tool {
    fn new(entry: Entry) -> Result<Tool> {
        let missing = |key: &str| format!("new tool {:?} needs `{key}`", entry.id);
        Ok(Tool {
            name: entry.name.with_context(|| missing("name"))?,
            format: entry.format.with_context(|| missing("format"))?,
            sessions: entry.sessions.with_context(|| missing("sessions"))?,
            exclude: entry.exclude.unwrap_or_default(),
            detect: entry.detect.unwrap_or_default(),
            enabled: entry.enabled.unwrap_or(true),
            id: entry.id,
        })
    }

    fn update(&mut self, entry: Entry) {
        if let Some(name) = entry.name {
            self.name = name;
        }
        if let Some(format) = entry.format {
            self.format = format;
        }
        if let Some(sessions) = entry.sessions {
            self.sessions = sessions;
        }
        if let Some(exclude) = entry.exclude {
            self.exclude = exclude;
        }
        if let Some(detect) = entry.detect {
            self.detect = detect;
        }
        if let Some(enabled) = entry.enabled {
            self.enabled = enabled;
        }
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.id.is_empty()
                && self
                    .id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "id must use lowercase letters, digits and dashes"
        );
        ensure!(!self.name.trim().is_empty(), "name is empty");
        ensure!(!self.format.trim().is_empty(), "format is empty");
        ensure!(!self.sessions.is_empty(), "sessions is empty");

        // Check glob syntax as if only HOME were set, so defaults are checked;
        // patterns that are nothing but an optional variable get a stand-in.
        let only_home = |name: &str| (name == "HOME").then(|| "/home".to_string());
        let all_set = |name: &str| Some(format!("/{name}"));
        for raw in self.sessions.iter().chain(&self.detect) {
            let pattern = match paths::expand(raw, &only_home, true)? {
                Some(pattern) => pattern,
                None => paths::expand(raw, &all_set, true)?.unwrap_or_default(),
            };
            ensure!(pattern.starts_with('/'), "path must be absolute: {raw:?}");
            glob::Pattern::new(&pattern).with_context(|| format!("bad glob {raw:?}"))?;
        }
        for raw in &self.exclude {
            ensure!(
                !raw.contains('/'),
                "exclude matches file names only: {raw:?}"
            );
            glob::Pattern::new(raw).with_context(|| format!("bad glob {raw:?}"))?;
        }
        Ok(())
    }

    /// Each session glob as it applies on this machine. The second value is
    /// `None` when a variable it needs is unset or it isn't absolute.
    pub fn session_patterns<'a>(&'a self, env: Env) -> Result<Vec<(&'a str, Option<String>)>> {
        self.sessions
            .iter()
            .map(|raw| {
                let pattern = paths::expand(raw, env, true)?.filter(|p| p.starts_with('/'));
                Ok((raw.as_str(), pattern))
            })
            .collect()
    }

    /// Whether a matched file should be ignored.
    pub fn excludes(&self, file_name: &str) -> bool {
        self.exclude
            .iter()
            .filter_map(|p| glob::Pattern::new(p).ok())
            .any(|p| p.matches(file_name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(name: &str) -> Option<String> {
        (name == "HOME").then(|| "/home/u".to_string())
    }

    /// Would discovery pick up `path` for `tool`?
    fn matches(registry: &Registry, id: &str, env: Env, path: &str) -> bool {
        let tool = registry.get(id).unwrap();
        let name = path.rsplit('/').next().unwrap();
        let options = glob::MatchOptions {
            require_literal_separator: true,
            ..Default::default()
        };
        !tool.excludes(name)
            && tool
                .session_patterns(env)
                .unwrap()
                .into_iter()
                .filter_map(|(_, p)| p)
                .any(|p| glob::Pattern::new(&p).unwrap().matches_with(path, options))
    }

    #[test]
    fn builtin_covers_every_requested_tool() {
        let registry = Registry::builtin().unwrap();
        let ids: Vec<&str> = registry.tools.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "claude-code",
                "codex",
                "opencode",
                "kilo",
                "kilo-legacy",
                "command-code",
                "freebuff",
                "gemini",
                "antigravity",
                "hermes",
                "zed",
                "zed-text"
            ]
        );
    }

    #[test]
    fn builtin_patterns_match_documented_layouts() {
        let r = Registry::builtin().unwrap();
        let yes = [
            (
                "claude-code",
                "/home/u/.claude/projects/-home-u-app/0b6c.jsonl",
            ),
            (
                "claude-code",
                "/home/u/.claude/projects/-home-u-app/0b6c/subagents/agent-1.jsonl",
            ),
            (
                "claude-code",
                "/home/u/.claude/projects/p/0b6c/subagents/workflows/wf_1/agent-2.jsonl",
            ),
            (
                "codex",
                "/home/u/.codex/sessions/2026/12/22/rollout-2026-12-22T10-00-00-0199.jsonl",
            ),
            (
                "codex",
                "/home/u/.codex/sessions/2026/12/01/rollout-2026-12-01T10-00-00-0199.jsonl.zst",
            ),
            (
                "codex",
                "/home/u/.codex/archived_sessions/rollout-2026-12-01T10-00-00-0199.jsonl",
            ),
            ("opencode", "/home/u/.local/share/opencode/opencode.db"),
            ("kilo", "/home/u/.local/share/kilo/kilo.db"),
            (
                "kilo-legacy",
                "/home/u/.config/Code - OSS/User/globalStorage/kilocode.kilo-code/tasks/1/api_conversation_history.json",
            ),
            (
                "command-code",
                "/home/u/.commandcode/projects/home-u-app/9f2.jsonl",
            ),
            (
                "freebuff",
                "/home/u/.config/manicode/projects/app/chats/2026-12-22T10-00-00.000Z/chat-messages.json",
            ),
            (
                "gemini",
                "/home/u/.gemini/tmp/app/chats/session-2026-12-22T10-00-1a2b.jsonl",
            ),
            (
                "gemini",
                "/home/u/.gemini/tmp/app/chats/session-2025-10-01T10-00-1a2b.json",
            ),
            (
                "gemini",
                "/home/u/.gemini/tmp/app/chats/0199-parent/0199-child.jsonl",
            ),
            (
                "antigravity",
                "/home/u/.gemini/antigravity-cli/brain/0199/.system_generated/logs/transcript.jsonl",
            ),
            (
                "antigravity",
                "/home/u/.gemini/antigravity/conversations/0199.db",
            ),
            ("hermes", "/home/u/.hermes/state.db"),
            ("hermes", "/home/u/.hermes/profiles/work/state.db"),
            ("zed", "/home/u/.local/share/zed/threads/threads.db"),
            (
                "zed-text",
                "/home/u/.local/share/zed/conversations/Fix the build - 1.zed.json",
            ),
        ];
        for (id, path) in yes {
            assert!(matches(&r, id, &home, path), "{id} should match {path}");
        }
        let no = [
            (
                "claude-code",
                "/home/u/.claude/projects/p/0b6c.orphaned-20261201-x.jsonl",
            ),
            ("claude-code", "/home/u/.claude/history.jsonl"),
            (
                "claude-code",
                "/home/u/.claude/projects/p/0b6c/subagents/workflows/wf_1/journal.jsonl",
            ),
            ("opencode", "/home/u/.local/share/opencode/opencode.db-wal"),
            (
                "command-code",
                "/home/u/.commandcode/projects/p/9f2.checkpoints.jsonl",
            ),
            (
                "command-code",
                "/home/u/.commandcode/projects/p/9f2.prompts.jsonl",
            ),
            (
                "command-code",
                "/home/u/.commandcode/projects/p/9f2.meta.json",
            ),
            ("gemini", "/home/u/.gemini/tmp/app/logs.json"),
            (
                "antigravity",
                "/home/u/.gemini/antigravity-cli/brain/0199/.system_generated/logs/transcript_full.jsonl",
            ),
            (
                "antigravity",
                "/home/u/.gemini/antigravity-cli/conversation_summaries.db",
            ),
            ("hermes", "/home/u/.hermes/sessions/sessions.json"),
            ("zed", "/home/u/.local/share/zed/db/0-stable/db.sqlite"),
        ];
        for (id, path) in no {
            assert!(
                !matches(&r, id, &home, path),
                "{id} should not match {path}"
            );
        }
    }

    #[test]
    fn environment_overrides_move_the_patterns() {
        let r = Registry::builtin().unwrap();
        let env = |name: &str| match name {
            "HOME" => Some("/home/u".to_string()),
            "CODEX_HOME" => Some("/data/codex".to_string()),
            "XDG_DATA_HOME" => Some("/data/share".to_string()),
            "GEMINI_CLI_HOME" => Some("/data/gemini".to_string()),
            "HERMES_HOME" => Some("/data/hermes".to_string()),
            _ => None,
        };
        let path = "/data/codex/sessions/2026/12/22/rollout-x.jsonl";
        assert!(matches(&r, "codex", &env, path));
        assert!(matches(&r, "kilo", &env, "/data/share/kilo/kilo.db"));
        let path = "/data/gemini/.gemini/tmp/app/chats/session-x.jsonl";
        assert!(matches(&r, "gemini", &env, path));
        assert!(matches(&r, "hermes", &env, "/data/hermes/state.db"));
        let skipped = r.get("kilo").unwrap().session_patterns(&env).unwrap();
        assert_eq!(skipped.last().unwrap(), &("${KILO_DB}", None));
    }

    #[test]
    fn lists_the_variables_paths_use() {
        let names = Registry::builtin().unwrap().variables();
        for name in ["HOME", "CLAUDE_CONFIG_DIR", "XDG_DATA_HOME", "KILO_DB"] {
            assert!(names.contains(name), "{name}");
        }
        assert!(names.iter().all(|name| !name.is_empty()));
    }

    #[test]
    fn user_file_overrides_adds_and_disables() {
        let mut r = Registry::builtin().unwrap();
        r.apply(
            r#"
            [[tool]]
            id = "claude-code"
            sessions = ["/srv/claude/*.jsonl"]
            [[tool]]
            id = "kilo-legacy"
            enabled = false
            [[tool]]
            id = "my-agent"
            name = "My Agent"
            format = "claude-jsonl"
            sessions = ["~/.my-agent/*.jsonl"]
            "#,
        )
        .unwrap();
        let claude = r.get("claude-code").unwrap();
        assert_eq!(claude.sessions, ["/srv/claude/*.jsonl"]);
        assert_eq!(claude.name, "Claude Code");
        assert!(!r.get("kilo-legacy").unwrap().enabled);
        assert!(r.get("my-agent").unwrap().enabled);
    }

    #[test]
    fn rejects_bad_entries() {
        let new = |body: &str| {
            let text = format!("[[tool]]\nid = \"x\"\nname = \"X\"\nformat = \"f\"\n{body}\n");
            Registry::builtin().unwrap().apply(&text)
        };
        assert!(new("sessions = [\"/a/*.jsonl\"]").is_ok());
        assert!(new("").is_err(), "sessions required");
        assert!(new("sessions = []").is_err());
        assert!(new("sessions = [\"relative/*.jsonl\"]").is_err());
        assert!(new("sessions = [\"/a/[\"]").is_err());
        assert!(new("sessions = [\"/a\"]\nexclude = [\"b/c\"]").is_err());
        assert!(
            new("sessions = [\"/a\"]\npath = \"/b\"").is_err(),
            "unknown key"
        );
        let twice = "[[tool]]\nid = \"codex\"\n[[tool]]\nid = \"codex\"\n";
        assert!(Registry::builtin().unwrap().apply(twice).is_err());
    }
}
