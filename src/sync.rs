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
use crate::budget::Budget;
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
/// Stored-data ceiling per canonical body (plan limits): 256 KiB, cut
/// after redaction so the cut cannot split a secret from its pattern.
const MAX_STORED_BODY: usize = 256 * 1024;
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
    /// Sessions whose refresh was damaged or incomplete: prior snapshot kept,
    /// session withheld, retry next sync.
    pub withheld: usize,
    /// Stored values rewritten because the redaction rules changed.
    pub redacted: usize,
    /// Tools with sessions here that nothing reads yet.
    pub unread: Vec<String>,
    /// Stored sessions from projects that are now excluded.
    pub stored_excluded: usize,
    /// Deleted text is still in the store files because a reader held the
    /// log; the next sync finishes it. See `Store::purge`.
    pub purge_pending: bool,
    /// A budget stopped the run (deadline, free space, entry/byte caps);
    /// what loaded is committed, the rest waits for the next sync.
    pub stopped: Option<String>,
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
        report.purge_pending = !store.purge()?;
    }

    let mut budget = Budget::new();
    let store_home = store.path().parent().and_then(|d| fs::canonicalize(d).ok());
    let store_dir = store
        .path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let stopped_early = !budget.free_ok(&store_dir);

    let loader = Loader {
        redactor: &redactor,
        excluder: &excluder,
        home: home.as_deref(),
        store_tool_output: config.privacy.store_tool_output,
        policy_epoch: epoch,
    };
    'tools: for tool in registry.tools.iter().filter(|tool| tool.enabled) {
        if stopped_early || budget.expired() {
            break;
        }
        // Folders seen now and folders `init` saw.
        let (files, unreadable) = find(
            tool,
            &[env, &remembered],
            &mut budget,
            store_home.as_deref(),
        )?;
        let Some(adapter) = adapters::for_format(&tool.format) else {
            if !files.is_empty() {
                report.unread.push(tool.name.clone());
            }
            continue;
        };
        // Failures are re-recorded from scratch each sync, so a source that
        // is gone (or readable again) does not leave a stale problem behind.
        store.clear_failures(&tool.id)?;
        for path in unreadable {
            report.failed += 1;
            loader.record_failure(store, tool, adapter, &path, "could not be listed")?;
        }
        if files.is_empty() {
            continue;
        }
        let listed = match caught(|| adapter.list(&files)) {
            Ok(listed) => listed,
            Err(error) => {
                report.failed += 1;
                loader.record_failure(store, tool, adapter, &files[0], &error)?;
                continue;
            }
        };
        // A skipped source is a reported problem, and its session — prior
        // snapshot included — is withheld until a clean read: never a
        // silent skip, never stale text left searchable (H1/M2).
        for skipped in &listed.skipped {
            report.failed += 1;
            loader.record_failure(store, tool, adapter, &skipped.path, &skipped.reason)?;
            if let Some(external_id) = &skipped.external_id {
                let session = SessionRef {
                    external_id: external_id.clone(),
                    parent_external_id: skipped.parent_external_id.clone(),
                    files: vec![skipped.path.clone()],
                    fingerprint: String::new(),
                };
                loader.withhold_session(
                    store,
                    &tool.id,
                    &session,
                    "unreadable",
                    &loader.redactor.text(&skipped.reason),
                    None,
                    None,
                )?;
            }
        }
        let sessions = listed.sessions;
        for session in sessions {
            if budget.expired() || !budget.free_ok(&store_dir) {
                break 'tools;
            }
            let deadline = budget.attempt_deadline();
            match caught(|| loader.load(store, &tool.id, adapter, &session, deadline)) {
                Ok(Outcome::Loaded { messages }) => {
                    report.loaded += 1;
                    report.messages += messages;
                }
                Ok(Outcome::Withheld { skipped }) => {
                    report.withheld += 1;
                    report.skipped_records += skipped;
                }
                Ok(Outcome::Unchanged) => report.unchanged += 1,
                Ok(Outcome::Forgotten) => report.forgotten += 1,
                Ok(Outcome::Excluded) => report.excluded += 1,
                Ok(Outcome::Empty) => {}
                Err(error) => {
                    report.failed += 1;
                    if error == "the reader crashed on this file" {
                        loader.withhold_session(
                            store,
                            &tool.id,
                            &session,
                            "unreadable",
                            &loader.redactor.text(&error),
                            None,
                            None,
                        )?;
                    }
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
    report.stopped = budget.stop_reason().map(str::to_string);
    store.add_redactions(&redactor.counts())?;
    if report.stopped.is_none() {
        store.set_state("last_sync_at", &redactor.text(&time::now().to_string()))?;
    }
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

/// The quarantine category for an adapter error, from its (positional) text.
fn category_for(detail: &str) -> &'static str {
    if detail.contains("unfinished") {
        "incomplete"
    } else if detail.contains("changed") {
        "changed"
    } else if detail.contains("limit")
        || detail.contains("too large")
        || detail.contains("too many")
    {
        "limit"
    } else {
        "unreadable"
    }
}

/// The line number in a `line N` position, for the quarantine record.
fn skipped_line(at: Option<&str>) -> Option<i64> {
    at.and_then(|text| text.strip_prefix("line "))
        .and_then(|number| number.parse().ok())
}

/// Every file matching the tool's patterns under any of `envs`, and the paths
/// that couldn't be listed.
fn find(
    tool: &Tool,
    envs: &[Env],
    budget: &mut Budget,
    store_dir: Option<&Path>,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    // Roots that must never be read from: the home directory itself, and
    // anything overlapping the store's own folder (plan v1.7 root rules).
    // Discovery hands candidates to the adapter, whose directory binding
    // refuses symlinked components; these checks refuse by identity.
    let home_dir = envs
        .iter()
        .find_map(|env| env("HOME"))
        .and_then(|home| fs::canonicalize(home).ok());
    let options = MatchOptions {
        require_literal_separator: true,
        ..MatchOptions::new()
    };
    // Keyed by real path, so a folder reached two ways is read once.
    let mut files = BTreeMap::new();
    let mut unreadable = BTreeSet::new();
    'envs: for env in envs {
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
                        if wanted {
                            // Keyed by real path when there is one, so a
                            // folder reached two ways is read once. A match
                            // that cannot be canonicalized (broken link,
                            // vanished mid-glob) or is not a regular file
                            // still goes to the adapter, whose list reports
                            // it as skipped and withholds its session —
                            // discovery must not drop it silently (H1/M2).
                            // Only a forbidden root stops here, already loud.
                            let real = fs::canonicalize(&path).ok();
                            if let Some(real) = &real {
                                let parent = real.parent().unwrap_or(real);
                                let forbidden = home_dir.as_deref() == Some(parent)
                                    || store_dir.is_some_and(|dir| {
                                        parent == dir
                                            || parent.starts_with(dir)
                                            || dir.starts_with(parent)
                                    });
                                if forbidden {
                                    unreadable.insert(path.clone());
                                    continue;
                                }
                            }
                            let key = real.unwrap_or_else(|| path.clone());
                            if files.contains_key(&key) {
                                continue;
                            }
                            let size = fs::metadata(&key).map_or(0, |meta| {
                                if meta.is_file() { meta.len() } else { 0 }
                            });
                            if !budget.try_charge(size) {
                                break 'envs;
                            }
                            files.insert(key, path);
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
    },
    /// Damaged or incomplete source: nothing from this read was published,
    /// the prior snapshot (if any) is kept and withheld, and the same input
    /// is retried on the next sync.
    Withheld {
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
        deadline: std::time::Instant,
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
            pending: Vec::new(),
        };
        let loaded = match adapter.load(session, &mut writer, deadline) {
            Ok(loaded) => loaded,
            // Dropping the writer undoes whatever it wrote.
            Err(e) if e.is::<Excluded>() => return Ok(Outcome::Excluded),
            Err(e) => {
                let detail = format!("{e:#}");
                let cwd = writer.cwd.clone();
                drop(writer);
                let category = category_for(&detail);
                self.withhold_session(
                    store,
                    tool,
                    session,
                    category,
                    &self.redactor.text(&detail),
                    cwd.as_deref(),
                    None,
                )?;
                // Withheld, not failed: the prior snapshot is kept and this
                // same input is retried next sync (C17).
                return Ok(Outcome::Withheld { skipped: 0 });
            }
        };
        // Text blocks buffered for a joint redaction scan go out now, before
        // anything below reads the writer's counts.
        writer.flush_pending()?;
        if loaded.skipped > 0 {
            // C17: publish nothing from a damaged or partial read. Dropping
            // the writer rolls its transaction back, so the prior snapshot
            // (if any) is untouched; quarantine withholds the session, and
            // the stored fingerprint still names the last clean read, so the
            // same damaged input is retried next time.
            let detail = self.redactor.text(&format!(
                "{} records could not be read, the first at {}",
                loaded.skipped,
                loaded.skipped_at.as_deref().unwrap_or("?"),
            ));
            let cwd = writer.cwd.clone();
            let skipped = loaded.skipped;
            let line = skipped_line(loaded.skipped_at.as_deref());
            drop(writer);
            self.withhold_session(
                store,
                tool,
                session,
                "incomplete",
                &detail,
                cwd.as_deref(),
                line,
            )?;
            return Ok(Outcome::Withheld { skipped });
        }
        if writer.messages == 0 && previous.is_none() {
            return Ok(Outcome::Empty);
        }

        let locator = session
            .files
            .first()
            .map(|path| self.shown_path(path, writer.cwd.as_deref()));
        for path in &session.files {
            let shown = self.shown_path(path, writer.cwd.as_deref());
            writer
                .session
                .source(&shown, &fingerprint, adapter.version(), None)?;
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
        Ok(Outcome::Loaded { messages })
    }

    /// Records a withheld session with its reason. `detail` must already be
    /// redacted and positional (no file content).
    #[allow(clippy::too_many_arguments)]
    fn withhold_session(
        &self,
        store: &Store,
        tool: &str,
        session: &SessionRef,
        category: &str,
        detail: &Redacted,
        cwd: Option<&str>,
        source_line: Option<i64>,
    ) -> Result<()> {
        let id = self.redactor.id(&session.external_id);
        let locator = session
            .files
            .first()
            .map_or_else(|| self.redactor.text(""), |path| self.shown_path(path, cwd));
        store.withhold(
            tool,
            &id,
            &locator,
            category,
            detail,
            &self.policy_epoch,
            source_line,
        )
    }

    /// A path as it may be stored: Claude Code names a folder after the
    /// project's path, spelt so that a token in it can slip past its pattern;
    /// then keep only the file name.
    fn shown_path(&self, path: &Path, cwd: Option<&str>) -> Redacted {
        let secret_cwd = cwd.is_some_and(|cwd| self.redactor.text(cwd).as_str() != cwd);
        let shown = match path.file_name() {
            Some(name) if secret_cwd => Path::new(name),
            _ => path,
        };
        self.redactor.text(&shown.to_string_lossy())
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

/// Cuts a redacted body to [`MAX_STORED_BODY`], keeping both ends and
/// marking the cut. Sized so the marker fits inside the ceiling.
fn cap_stored_body(content: Redacted) -> Redacted {
    if content.as_str().len() <= MAX_STORED_BODY {
        content
    } else {
        content.cut_middle(MAX_STORED_BODY / 2 - 32)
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
    /// Consecutive text blocks of one source record, held until the record
    /// ends so redaction scans across their boundaries (M3).
    pending: Vec<PendingText>,
}

/// One text block awaiting its record-mates, still unredacted.
struct PendingText {
    external_id: SafeId,
    /// File, line and block in the source; only file and line group blocks.
    position: (usize, u64, usize),
    role: Role,
    kind: Kind,
    tool_name: Option<String>,
    text: String,
    created_at: Option<i64>,
    undone: bool,
}

impl Writer<'_> {
    /// Writes the buffered blocks. Each block is redacted on its own unless
    /// the blocks joined redact differently — a secret straddling a
    /// boundary — in which case the joined text is stored once, in the
    /// first block's row, and the rest are dropped.
    fn flush_pending(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let pending = std::mem::take(&mut self.pending);
        let redactor = self.loader.redactor;
        if pending.len() == 1 {
            let block = pending.into_iter().next().expect("one");
            let content = redactor.text(&block.text);
            return self.store(block, content);
        }
        let each: Vec<Redacted> = pending.iter().map(|b| redactor.text(&b.text)).collect();
        let joined_raw: String = pending.iter().map(|b| b.text.as_str()).collect();
        let joined = redactor.text(&joined_raw);
        let concat: String = each.iter().map(|r| r.as_str()).collect();
        if joined.as_str() == concat {
            for (block, content) in pending.into_iter().zip(each) {
                self.store(block, content)?;
            }
        } else {
            let mut blocks = pending.into_iter();
            let first = blocks.next().expect("many");
            self.store(first, joined)?;
        }
        Ok(())
    }

    /// Stores one already-redacted text block.
    fn store(&mut self, block: PendingText, content: Redacted) -> Result<()> {
        if content.is_blank() {
            return Ok(());
        }
        let content = cap_stored_body(content);
        let prompt = (block.role == Role::User && block.kind == Kind::Text)
            .then(|| content.clone());
        let tool_name = block
            .tool_name
            .map(|name| self.loader.redactor.text(&name));
        let stored = self.session.message(NewMessage {
            external_id: block.external_id,
            role: block.role,
            kind: block.kind,
            tool_name,
            content,
            created_at: block.created_at,
            undone: block.undone,
            source_line: i64::try_from(block.position.1).ok(),
            source_block: i64::try_from(block.position.2).ok(),
        })?;
        if stored {
            self.messages += 1;
            self.first_prompt = self.first_prompt.take().or(prompt);
        } else {
            self.forgotten = true;
        }
        Ok(())
    }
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
        // Text blocks of one record are buffered until the record ends, so
        // a secret split across blocks is redacted whole (M3), not stored
        // in halves no rule can see.
        if message.kind == Kind::Text && matches!(message.content, Content::Text(_)) {
            let Message {
                id,
                position,
                role,
                kind,
                tool_name,
                content,
                created_at,
                undone,
            } = message;
            let Content::Text(text) = content else {
                return Ok(());
            };
            let redactor = self.loader.redactor;
            let same_record = self
                .pending
                .last()
                .is_some_and(|b| b.position.0 == position.0 && b.position.1 == position.1);
            if !same_record && !self.pending.is_empty() {
                self.flush_pending()?;
            }
            let external_id = match &id {
                Some(id) => redactor.id(id),
                None => SafeId::local(position),
            };
            self.pending.push(PendingText {
                external_id,
                position,
                role,
                kind,
                tool_name,
                text,
                created_at,
                undone,
            });
            return Ok(());
        }
        self.flush_pending()?;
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
        let content = cap_stored_body(content);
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
