//! `memoryd sync`: reads new and changed sessions into the store. One runs at a
//! time, and it never deletes: that is `forget`'s job.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use glob::MatchOptions;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::adapters::{self, Adapter, Content, FileTouch, Kind, Message, Role, SessionRef, Sink};
use crate::config::Config;
use crate::db::{NewMessage, SessionMeta, SessionWriter, Store, policy_epoch};
use crate::lock::Lock;
use crate::paths::Env;
use crate::project::{self, Excluder};
use crate::redact::{Redacted, Redactor, SafeId};
use crate::registry::{Registry, Tool};
use crate::time;

/// Longer tool output keeps only this much at each end.
const TOOL_OUTPUT_KEEP: usize = 4 * 1024;
const TITLE_CHARS: usize = 120;
/// Where `init` records the variables the source folders were found with.
const SOURCE_ENV: &str = "source_env";

/// What a sync did.
#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub loaded: usize,
    /// Messages in the loaded sessions.
    pub messages: usize,
    pub unchanged: usize,
    /// Sessions from excluded projects.
    pub excluded: usize,
    /// Sessions that `forget` removed.
    pub forgotten: usize,
    pub failed: usize,
    pub skipped_records: u32,
    /// Stored values rewritten because the redaction rules changed.
    pub redacted: usize,
    /// Tools with sessions here that nothing reads yet.
    pub unread: Vec<String>,
    /// Stored sessions from projects that are now excluded.
    pub stored_excluded: usize,
    /// Why deleted text couldn't be purged yet.
    pub purge_error: Option<String>,
}

/// Remembers the variables that source folders depend on, so that a sync
/// started by an agent, with another environment, looks in the same places.
pub fn record_sources(
    store: &Store,
    registry: &Registry,
    redactor: &Redactor,
    env: Env,
) -> Result<()> {
    let mut found = serde_json::Map::new();
    for name in registry.variables() {
        // A value that looks like a secret is left out, not stored.
        if let Some(value) = env(&name)
            && redactor.text(&value).as_str() == value
        {
            found.insert(name, Value::String(value));
        }
    }
    store.set_state(SOURCE_ENV, &redactor.json(&Value::Object(found)))
}

fn recorded_sources(store: &Store) -> Result<HashMap<String, String>> {
    Ok(match store.state(SOURCE_ENV)? {
        Some(json) => serde_json::from_str(&json).context("reading the recorded source folders")?,
        None => HashMap::new(),
    })
}

/// Loads whatever is new or changed. Holding the lock is required.
pub fn run(
    _lock: &Lock,
    store: &mut Store,
    config: &Config,
    registry: &Registry,
    env: Env,
) -> Result<Report> {
    let redactor = Redactor::new(&config.privacy.redact_patterns)?;
    let recorded = recorded_sources(store)?;
    let remembered = |name: &str| recorded.get(name).cloned();
    let either = |name: &str| env(name).or_else(|| remembered(name));
    let excluder = Excluder::new(&config.privacy.exclude_projects, &either)?;
    let home = either("HOME").map(PathBuf::from);
    let mut report = Report::default();

    let epoch = policy_epoch(redactor.version(), config.privacy.store_tool_output);
    store.set_state("policy_epoch", &redactor.text(&epoch))?;

    // First finish what new rules or an interrupted forget left to do.
    if store.state("redaction_version")?.as_deref() != Some(redactor.version()) {
        report.redacted = store.redact_again(&redactor, config.privacy.store_tool_output)?;
    }
    if store.purge_pending()? {
        report.purge_error = store.purge().err().map(|e| format!("{e:#}"));
    }

    let loader = Loader {
        redactor: &redactor,
        excluder: &excluder,
        home: home.as_deref(),
        store_tool_output: config.privacy.store_tool_output,
        policy_epoch: epoch,
    };
    for tool in registry.tools.iter().filter(|tool| tool.enabled) {
        // Folders seen now and folders `init` saw.
        let (files, unreadable) = find(tool, &[env, &remembered])?;
        if files.is_empty() && unreadable.is_empty() {
            continue;
        }
        let Some(adapter) = adapters::for_format(&tool.format) else {
            if !files.is_empty() {
                report.unread.push(tool.name.clone());
            }
            continue;
        };
        store.clear_failures(&tool.id)?;
        for path in unreadable {
            report.failed += 1;
            loader.record_failure(store, tool, adapter, &path, "could not be listed")?;
        }
        let sessions = match caught(|| adapter.list(&files)) {
            Ok(sessions) => sessions,
            Err(error) => {
                report.failed += 1;
                loader.record_failure(store, tool, adapter, &files[0], &error)?;
                continue;
            }
        };
        for session in sessions {
            match caught(|| loader.load(store, &tool.id, adapter, &session)) {
                Ok(Outcome::Loaded { messages, skipped }) => {
                    report.loaded += 1;
                    report.messages += messages;
                    report.skipped_records += skipped;
                }
                Ok(Outcome::Unchanged) => report.unchanged += 1,
                Ok(Outcome::Forgotten) => report.forgotten += 1,
                Ok(Outcome::Excluded) => report.excluded += 1,
                Ok(Outcome::Empty) => {}
                Err(error) => {
                    report.failed += 1;
                    loader.record_failure(store, tool, adapter, &session.files[0], &error)?;
                }
            }
        }
    }

    report.stored_excluded = store
        .sessions()?
        .iter()
        .filter(|session| {
            [&session.cwd, &session.project]
                .into_iter()
                .flatten()
                .any(|dir| excluder.excludes(Path::new(dir)))
        })
        .count();
    store.set_state("last_sync_at", &redactor.text(&time::now().to_string()))?;
    Ok(report)
}

/// Runs `work`, turning a panic in an adapter into an error. The panic message
/// is dropped, as it can quote the file being read.
fn caught<T>(work: impl FnOnce() -> Result<T>) -> Result<T, String> {
    match panic::catch_unwind(AssertUnwindSafe(work)) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => Err(format!("{e:#}")),
        Err(_) => Err("the reader crashed on this file".to_string()),
    }
}

/// Every file matching the tool's patterns under any of `envs`, and the paths
/// that couldn't be listed.
fn find(tool: &Tool, envs: &[Env]) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let options = MatchOptions {
        require_literal_separator: true,
        ..MatchOptions::new()
    };
    // Keyed by real path, so a folder reached two ways is read once.
    let mut files = BTreeMap::new();
    let mut unreadable = BTreeSet::new();
    for env in envs {
        for (_, pattern) in tool.session_patterns(env)? {
            let Some(pattern) = pattern else {
                continue;
            };
            for found in glob::glob_with(&pattern, options)? {
                match found {
                    Ok(path) => {
                        let wanted = path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| !tool.excludes(name));
                        if wanted
                            && let Ok(real) = fs::canonicalize(&path)
                            && real.is_file()
                        {
                            files.entry(real).or_insert(path);
                        }
                    }
                    Err(e) => {
                        unreadable.insert(e.path().to_path_buf());
                    }
                }
            }
        }
    }
    Ok((
        files.into_values().collect(),
        unreadable.into_iter().collect(),
    ))
}

enum Outcome {
    Loaded {
        messages: usize,
        skipped: u32,
    },
    Unchanged,
    Forgotten,
    Excluded,
    /// Nothing to store, such as a file holding only a summary.
    Empty,
}

/// What every session of a sync needs.
struct Loader<'a> {
    redactor: &'a Redactor,
    excluder: &'a Excluder,
    home: Option<&'a Path>,
    store_tool_output: bool,
    policy_epoch: String,
}

impl Loader<'_> {
    fn load(
        &self,
        store: &mut Store,
        tool: &str,
        adapter: &dyn Adapter,
        session: &SessionRef,
    ) -> Result<Outcome> {
        let id = self.redactor.id(&session.external_id);
        let parent = session
            .parent_external_id
            .as_deref()
            .map(|parent| self.redactor.id(parent));
        // A new subagent of a forgotten session stays out too.
        if store.is_forgotten(tool, &id)?
            || match &parent {
                Some(parent) => store.is_forgotten(tool, parent)?,
                None => false,
            }
        {
            return Ok(Outcome::Forgotten);
        }
        // Hashed, as it names the files.
        let fingerprint = format!(
            "{:x}",
            Sha256::digest(format!("{}\n{}", adapter.version(), session.fingerprint))
        );
        let previous = store.load_state(tool, &id)?;
        let unchanged = previous.as_ref().is_some_and(|state| {
            state.fingerprint.as_deref() == Some(fingerprint.as_str())
                && state.policy_epoch == self.policy_epoch
                && state.quality == "complete"
                && !state.quarantined
        });
        if unchanged {
            return Ok(Outcome::Unchanged);
        }

        let mut writer = Writer {
            session: store.session_writer(tool, &id)?,
            loader: self,
            cwd: None,
            messages: 0,
            first_prompt: None,
            forgotten: false,
        };
        let loaded = match adapter.load(session, &mut writer) {
            Ok(loaded) => loaded,
            // Dropping the writer undoes whatever it wrote.
            Err(e) if e.is::<Excluded>() => return Ok(Outcome::Excluded),
            Err(e) => return Err(e),
        };
        if writer.messages == 0 && previous.is_none() {
            return Ok(Outcome::Empty);
        }

        let note = loaded.skipped_at.as_ref().map(|position| {
            self.redactor.text(&format!(
                "{} records could not be read, the first at {position}",
                loaded.skipped
            ))
        });
        // Claude Code names a folder after the project's path, spelt so that a
        // token in it can slip past its pattern: then keep only the file name.
        let secret_cwd = writer
            .cwd
            .as_deref()
            .is_some_and(|cwd| self.redactor.text(cwd).as_str() != cwd);
        let locator = session.files.first().map(|path| {
            let shown = match path.file_name() {
                Some(name) if secret_cwd => Path::new(name),
                _ => path,
            };
            self.redactor.text(&shown.to_string_lossy())
        });
        for path in &session.files {
            let shown = match path.file_name() {
                Some(name) if secret_cwd => Path::new(name),
                _ => path,
            };
            let shown = self.redactor.text(&shown.to_string_lossy());
            writer
                .session
                .source(&shown, &fingerprint, adapter.version(), note.as_ref())?;
        }
        let project = writer.cwd.as_deref().map(|cwd| {
            let root = project::repo_root(Path::new(cwd), self.home);
            self.redactor.text(&root.to_string_lossy())
        });
        // A title could repeat what `forget` removed from this copy.
        let title = match loaded.title {
            Some(title) if !writer.forgotten => Some(self.redactor.text(&title)),
            _ => writer.first_prompt,
        };
        let meta = SessionMeta {
            parent,
            title: title
                .map(|title| title.headline(TITLE_CHARS))
                .filter(|title| !title.is_blank()),
            cwd: writer.cwd.map(|cwd| self.redactor.text(&cwd)),
            project,
            fingerprint,
            redaction_version: self.redactor.version().to_string(),
            complete: loaded.skipped == 0,
            locator,
            policy_epoch: self.policy_epoch.clone(),
        };
        let messages = writer.messages;
        writer.session.finish(&meta)?;
        Ok(Outcome::Loaded {
            messages,
            skipped: loaded.skipped,
        })
    }

    fn record_failure(
        &self,
        store: &Store,
        tool: &Tool,
        adapter: &dyn Adapter,
        path: &Path,
        error: &str,
    ) -> Result<()> {
        store.record_failure(
            &tool.id,
            &self.redactor.text(&path.to_string_lossy()),
            adapter.version(),
            &self.redactor.text(error),
        )
    }
}

/// Redacts what an adapter reads and writes it to the store.
struct Writer<'a> {
    session: SessionWriter<'a>,
    loader: &'a Loader<'a>,
    /// Where the session started.
    cwd: Option<String>,
    messages: usize,
    first_prompt: Option<Redacted>,
    /// Whether a message was left out because `forget` removed it.
    forgotten: bool,
}

impl Sink for Writer<'_> {
    fn cwd(&mut self, dir: &str) -> Result<()> {
        if self.loader.excluder.excludes(Path::new(dir)) {
            return Err(Excluded.into());
        }
        self.cwd.get_or_insert_with(|| dir.to_string());
        Ok(())
    }

    fn message(&mut self, message: Message) -> Result<()> {
        let redactor = self.loader.redactor;
        let mut content = match &message.content {
            Content::Text(text) => redactor.text(text),
            Content::Json(value) => redactor.json(value),
        };
        if content.is_blank() {
            return Ok(());
        }
        if message.kind == Kind::ToolResult {
            // Tool result bodies are stored only on opt-in (C7).
            if !self.loader.store_tool_output {
                return Ok(());
            }
            // Cut only after redaction, which has seen the whole text.
            content = content.cut_middle(TOOL_OUTPUT_KEEP);
        }
        let external_id = match &message.id {
            Some(id) => redactor.id(id),
            None => SafeId::local(message.position),
        };
        let prompt =
            (message.role == Role::User && message.kind == Kind::Text).then(|| content.clone());
        let stored = self.session.message(NewMessage {
            external_id,
            role: message.role,
            kind: message.kind,
            tool_name: message.tool_name.map(|name| redactor.text(&name)),
            content,
            created_at: message.created_at,
            undone: message.undone,
            source_line: i64::try_from(message.position.1).ok(),
            source_block: i64::try_from(message.position.2).ok(),
        })?;
        if stored {
            self.messages += 1;
            self.first_prompt = self.first_prompt.take().or(prompt);
        } else {
            self.forgotten = true;
        }
        Ok(())
    }

    fn file(&mut self, touch: FileTouch) -> Result<()> {
        let path = self.loader.redactor.text(&touch.path.to_string_lossy());
        self.session.file(&path, touch.action)
    }
}

/// The session ran in an excluded project, so none of it is stored.
#[derive(Debug)]
struct Excluded;

impl fmt::Display for Excluded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the project is excluded")
    }
}

impl std::error::Error for Excluded {}
