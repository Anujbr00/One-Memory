//! Claude Code transcripts: a JSONL file per session, with subagents in files
//! of their own. The format is Claude Code's internal one and can change, so
//! unknown records are ignored.
//!
//! Not stored: thinking, system records, attachments (files, memory files and
//! tool listings), injected reminders, instruction files and images.
//!
//! Each file is read twice: once for what decides how its messages are stored
//! (directories, rewinds, the title), then for the messages.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Read};

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    Action, Adapter, Content, FileTouch, Kind, Listed, Loaded, Message, Role, SessionRef, Sink,
    SkippedSource,
};
use crate::binding::{BoundDir, Stamp, stamp_of};
use crate::budget::{MAX_TEMP_BYTES_PER_SESSION, TempBytes};
use crate::time;

/// Longer lines are drained in bounded chunks, skipped and counted (C15).
const MAX_RECORD: u64 = 4 * 1024 * 1024;
/// Per source file.
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_LINES_PER_FILE: u64 = 1_000_000;
/// Per JSON record.
const MAX_JSON_DEPTH: usize = 64;
const MAX_JSON_NODES: usize = 100_000;
const MAX_BLOCKS_PER_RECORD: usize = 256;
/// Per session, counting every emitted message.
const MAX_MESSAGES_PER_SESSION: usize = 1_000_000;

/// Files that hold instructions for agents; their contents are not stored.
const INSTRUCTION_FILES: &[&str] = &[
    "CLAUDE.md",
    "CLAUDE.local.md",
    "AGENTS.md",
    "AGENTS.override.md",
    "GEMINI.md",
    "SKILL.md",
    ".cursorrules",
    ".windsurfrules",
];

pub struct ClaudeCode;

impl Adapter for ClaudeCode {
    fn version(&self) -> u32 {
        1
    }

    fn list(&self, files: &[PathBuf]) -> Result<Listed> {
        let mut sessions: BTreeMap<String, SessionRef> = BTreeMap::new();
        let mut skipped: Vec<SkippedSource> = Vec::new();
        // Each parent directory bound once. A directory that will not bind
        // (a symlinked component — say a symlinked HOME — the root, the home
        // directory) and a file that will not open each skip loudly: the
        // reason and the session the path names go back to sync, which
        // reports the problem and withholds any prior snapshot. Nothing is
        // skipped silently (H1/M2). Only a file that is not a session at
        // all (`identify` says so before any open) stays quiet.
        let mut dirs: HashMap<PathBuf, Option<BoundDir>> = HashMap::new();
        let mut bind_errors: HashMap<PathBuf, String> = HashMap::new();
        for path in files {
            let Some((id, parent_id)) = identify(path) else {
                continue;
            };
            let skip = |reason: String| SkippedSource {
                path: path.clone(),
                reason,
                external_id: Some(id.clone()),
                parent_external_id: parent_id.clone(),
            };
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                skipped.push(skip(format!(
                    "{} has no directory or file name",
                    path.display()
                )));
                continue;
            };
            let bound = match dirs.get(parent) {
                Some(Some(bound)) => Some(bound),
                Some(None) => None,
                None => match BoundDir::bind(parent) {
                    Ok(bound) => {
                        dirs.insert(parent.to_path_buf(), Some(bound));
                        dirs.get(parent).and_then(Option::as_ref)
                    }
                    Err(error) => {
                        bind_errors.insert(parent.to_path_buf(), format!("{error:#}"));
                        dirs.insert(parent.to_path_buf(), None);
                        None
                    }
                },
            };
            let Some(bound) = bound else {
                let reason = bind_errors
                    .get(parent)
                    .cloned()
                    .unwrap_or_else(|| "source directory could not be bound".to_string());
                skipped.push(skip(reason));
                continue;
            };
            let stamp = match bound.entry_stamp(name) {
                Ok(stamp) => stamp,
                Err(error) => {
                    skipped.push(skip(format!("{error:#}")));
                    continue;
                }
            };
            let session = sessions.entry(id.clone()).or_insert_with(|| SessionRef {
                external_id: id,
                parent_external_id: parent_id,
                files: Vec::new(),
                fingerprint: String::new(),
            });
            session.files.push(path.clone());
            writeln!(
                session.fingerprint,
                "{}\0{}\0{}\0{}\0{}.{}\0{}.{}",
                path.display(),
                stamp.dev,
                stamp.ino,
                stamp.size,
                stamp.mtime,
                stamp.mtime_nsec,
                stamp.ctime,
                stamp.ctime_nsec
            )?;
        }
        Ok(Listed {
            sessions: sessions.into_values().collect(),
            skipped,
        })
    }

    fn load(&self, session: &SessionRef, sink: &mut dyn Sink, deadline: Instant) -> Result<Loaded> {
        // Temporary bytes for this session (both passes of every file) are
        // charged against the per-session budget; crossing it withholds.
        let mut temp = TempBytes::new(MAX_TEMP_BYTES_PER_SESSION);
        // Every file is scanned, reporting its directories, before the first
        // message of any of them.
        let mut scans = Vec::with_capacity(session.files.len());
        for path in &session.files {
            let scan = Scan::read(path, sink, deadline)?;
            temp.charge(scan.bytes)?;
            scans.push(scan);
        }
        let mut loaded = Loaded {
            title: title(&scans),
            ..Loaded::default()
        };
        for (file, (path, scan)) in session.files.iter().zip(&scans).enumerate() {
            let mut reader = Reader {
                file,
                scan,
                calls: HashMap::new(),
                steering: scan.steering.clone(),
                emitted: 0,
            };
            let stats = for_each_record(path, deadline, |line, record| {
                reader.record(line, &record, sink)
            })?;
            temp.charge(stats.bytes)?;
            // Both passes must have accepted exactly the same bytes (C16).
            ensure!(
                stats.last_complete,
                "source file has an unfinished last line"
            );
            ensure!(
                stats.hash == scan.hash && stats.bytes == scan.bytes,
                "source file changed while reading"
            );
            let skips = stats.skips;
            loaded.skipped += skips.count;
            if let Some(line) = skips.first
                && loaded.skipped_at.is_none()
            {
                loaded.skipped_at = Some(format!("line {line}"));
            }
        }
        Ok(loaded)
    }
}

/// The session id and parent of a transcript file, or `None` if it isn't one.
fn identify(path: &Path) -> Option<(String, Option<String>)> {
    fn name(path: Option<&Path>) -> Option<&str> {
        path.and_then(Path::file_name)
            .and_then(|name| name.to_str())
    }
    let stem = path.file_stem()?.to_str()?;
    let dir = path.parent();
    let up = dir.and_then(Path::parent);
    // <session>/subagents/agent-x.jsonl, or
    // <session>/subagents/workflows/<run>/agent-x.jsonl
    let session = if name(dir) == Some("subagents") {
        name(up)
    } else if name(up) == Some("workflows") && name(up.and_then(Path::parent)) == Some("subagents")
    {
        name(up.and_then(Path::parent).and_then(Path::parent))
    } else {
        None
    };
    match (session, stem.strip_prefix("agent-")) {
        (Some(session), Some(agent)) => {
            Some((format!("{session}/{agent}"), Some(session.to_string())))
        }
        // A workflow's journal.jsonl and the like.
        (Some(_), None) => None,
        // Older versions put subagent files beside the session's.
        (None, Some(agent)) => Some(match first_session_id(path) {
            Some(session) => (format!("{session}/{agent}"), Some(session)),
            None => (stem.to_string(), None),
        }),
        (None, None) => Some((stem.to_string(), None)),
    }
}

fn first_session_id(path: &Path) -> Option<String> {
    let (_dir, _name, file, _stamp) = open_stable(path).ok()?;
    BufReader::new(file.take(1024 * 1024))
        .lines()
        .take(20)
        .map_while(Result::ok)
        .find_map(|line| {
            let record: Value = serde_json::from_str(&line).ok()?;
            record["sessionId"].as_str().map(str::to_string)
        })
}

#[derive(Default)]
struct Skips {
    count: u32,
    first: Option<u64>,
}

impl Skips {
    fn add(&mut self, line: u64) {
        self.count += 1;
        self.first.get_or_insert(line);
    }
}

/// The context attached to a source-read error.
fn reading(path: &Path) -> String {
    format!("reading {}", path.display())
}

/// Binds the file's directory and opens the file relative to it, without
/// following links. Only regular, single-link files within the size limit
/// are accepted.
fn open_stable(path: &Path) -> Result<(BoundDir, std::ffi::OsString, File, Stamp)> {
    let parent = path
        .parent()
        .with_context(|| format!("{} has no directory", path.display()))?;
    let name = path
        .file_name()
        .with_context(|| format!("{} has no file name", path.display()))?;
    let dir = BoundDir::bind(parent).with_context(|| reading(path))?;
    let (file, stamp) = dir.open_child(name).with_context(|| reading(path))?;
    ensure!(
        stamp.size <= MAX_FILE_BYTES,
        "source file limit: {} bytes is too large",
        stamp.size
    );
    Ok((dir, name.to_os_string(), file, stamp))
}

/// After EOF: the descriptor, the bytes read, the bound directory and its
/// entry must still be the same file with the same stamps and size (C16).
fn check_stable(
    dir: &BoundDir,
    name: &std::ffi::OsStr,
    file: &File,
    before: &Stamp,
    bytes: u64,
) -> Result<()> {
    let after = stamp_of(&file.metadata().with_context(|| {
        format!(
            "reading {}/{}",
            dir.path().display(),
            name.to_string_lossy()
        )
    })?);
    ensure!(
        after == *before && after.size == bytes,
        "source file changed while reading"
    );
    dir.check_entry(name, before).with_context(|| {
        format!(
            "reading {}/{}",
            dir.path().display(),
            name.to_string_lossy()
        )
    })
}

/// Drains the rest of an oversized line in bounded chunks, hashing the
/// discarded tail like every other consumed byte.
fn drain_line(reader: &mut BufReader<File>, hasher: &mut Sha256, path: &Path) -> Result<u64> {
    let mut total = 0u64;
    loop {
        let chunk = reader.fill_buf().with_context(|| reading(path))?;
        if chunk.is_empty() {
            return Ok(total);
        }
        let upto = chunk
            .iter()
            .position(|&b| b == b'\n')
            .map_or(chunk.len(), |at| at + 1);
        let done = chunk[upto - 1] == b'\n';
        hasher.update(&chunk[..upto]);
        total += upto as u64;
        reader.consume(upto);
        if done {
            return Ok(total);
        }
    }
}

/// JSON structure limits for one record: depth, node count, and content
/// blocks. Checked after parsing, before the record is handed on.
fn within_limits(record: &Value) -> bool {
    let mut nodes = 0usize;
    let mut blocks = 0usize;
    let mut stack: Vec<(&Value, usize, bool)> = vec![(record, 1, false)];
    while let Some((value, depth, in_content)) = stack.pop() {
        nodes += 1;
        if nodes > MAX_JSON_NODES || depth > MAX_JSON_DEPTH {
            return false;
        }
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    let is_content = key == "content" && child.is_array();
                    stack.push((child, depth + 1, is_content));
                }
            }
            Value::Array(items) => {
                if in_content {
                    blocks += items.len();
                    if blocks > MAX_BLOCKS_PER_RECORD {
                        return false;
                    }
                }
                for child in items {
                    stack.push((child, depth + 1, false));
                }
            }
            _ => {}
        }
    }
    true
}

struct ReadStats {
    skips: Skips,
    bytes: u64,
    hash: String,
    last_complete: bool,
}

/// Calls `each` with every record in `path`, one line at a time, from a
/// stable descriptor. Every consumed byte is hashed once, oversized tails
/// included; the file is rechecked after EOF.
fn for_each_record(
    path: &Path,
    deadline: Instant,
    mut each: impl FnMut(u64, Value) -> Result<()>,
) -> Result<ReadStats> {
    let (dir, name, file, before) = open_stable(path)?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buffer = Vec::new();
    let mut skips = Skips::default();
    let mut number = 0u64;
    let mut bytes = 0u64;
    let mut last_complete = true;
    loop {
        buffer.clear();
        let read = (&mut reader)
            .take(MAX_RECORD + 1)
            .read_until(b'\n', &mut buffer)
            .with_context(|| reading(path))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer);
        bytes += read as u64;
        number += 1;
        ensure!(bytes <= MAX_FILE_BYTES, "source file limit: too large");
        ensure!(
            number <= MAX_LINES_PER_FILE,
            "source file limit: too many lines"
        );
        if number.is_multiple_of(1024) {
            ensure!(
                Instant::now() < deadline,
                "source file limit: read deadline exceeded"
            );
        }
        let complete = buffer.ends_with(b"\n");
        last_complete = complete;
        if !complete && buffer.len() as u64 > MAX_RECORD {
            ensure!(
                Instant::now() < deadline,
                "source file limit: read deadline exceeded"
            );
            let drained = drain_line(&mut reader, &mut hasher, path)?;
            bytes += drained;
            ensure!(bytes <= MAX_FILE_BYTES, "source file limit: too large");
            skips.add(number);
            continue;
        }
        let line = buffer.trim_ascii();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<Value>(line) {
            Ok(record) if within_limits(&record) => each(number, record)?,
            Ok(_) => skips.add(number),
            // A last line without a newline is still being written.
            Err(_) if !complete => {}
            Err(_) => skips.add(number),
        }
    }
    check_stable(&dir, &name, reader.get_ref(), &before, bytes)?;
    Ok(ReadStats {
        skips,
        bytes,
        hash: format!("{:x}", hasher.finalize()),
        last_complete,
    })
}

/// What the whole file says, needed before its first message is stored.
#[derive(Default)]
struct Scan {
    /// Bytes and hash of the accepted first pass; the second pass must
    /// accept exactly the same ones.
    bytes: u64,
    hash: String,
    cwds: HashSet<String>,
    ids: HashSet<u64>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    /// (hash of the message it summarises, summary)
    summaries: Vec<(u64, String)>,
    first_prompt: Option<String>,
    /// Records on branches the user rewound past.
    undone: HashSet<u64>,
    /// Prompts typed mid-turn that have an attachment record, counted by text.
    steering: HashMap<u64, u32>,
}

struct Entry {
    id: u64,
    parent: Option<u64>,
    prompt: bool,
}

impl Scan {
    fn read(path: &Path, sink: &mut dyn Sink, deadline: Instant) -> Result<Scan> {
        let mut scan = Scan::default();
        let mut entries = Vec::new();
        let stats = for_each_record(path, deadline, |_, record| {
            if let Some(cwd) = record["cwd"].as_str()
                && !scan.cwds.contains(cwd)
            {
                // An excluded project stops the scan here, at its first line.
                sink.cwd(cwd)?;
                scan.cwds.insert(cwd.to_string());
            }
            let text = |name: &str| {
                record[name]
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
                    .map(str::to_string)
            };
            match record["type"].as_str() {
                Some("custom-title") => scan.custom_title = text("customTitle"),
                Some("ai-title") => scan.ai_title = text("aiTitle"),
                Some("summary") => {
                    if let (Some(leaf), Some(summary)) = (text("leafUuid"), text("summary")) {
                        scan.summaries.push((hash(&leaf), summary));
                    }
                }
                Some("attachment") if record["attachment"]["type"] == "queued_command" => {
                    let prompt = block_text(&record["attachment"]["prompt"]);
                    *scan
                        .steering
                        .entry(hash(strip_reminders(&prompt)))
                        .or_default() += 1;
                }
                _ => {}
            }
            let prompt = typed_prompt(&record);
            if let Some(id) = record["uuid"].as_str() {
                let parent = record["parentUuid"]
                    .as_str()
                    .or_else(|| record["logicalParentUuid"].as_str());
                scan.ids.insert(hash(id));
                entries.push(Entry {
                    id: hash(id),
                    parent: parent.map(hash),
                    prompt: prompt.is_some(),
                });
            }
            if scan.first_prompt.is_none() {
                scan.first_prompt = prompt;
            }
            Ok(())
        })?;
        // An unterminated last line is still being written: defer the whole
        // publication rather than store a prefix of the session.
        ensure!(
            stats.last_complete,
            "source file has an unfinished last line"
        );
        scan.bytes = stats.bytes;
        scan.hash = stats.hash;
        scan.undone = rewound(&entries);
        Ok(scan)
    }
}

/// Records on branches left by going back to an earlier prompt: where two
/// prompts follow the same record, all but the last were undone, along with
/// everything after them.
fn rewound(entries: &[Entry]) -> HashSet<u64> {
    let prompts: Vec<(u64, u64)> = entries
        .iter()
        .filter(|entry| entry.prompt)
        .filter_map(|entry| Some((entry.parent?, entry.id)))
        .collect();
    let latest: HashMap<u64, u64> = prompts.iter().copied().collect();
    let superseded: HashSet<u64> = prompts
        .iter()
        .filter(|(parent, id)| latest.get(parent) != Some(id))
        .map(|&(_, id)| id)
        .collect();
    let mut undone = HashSet::new();
    for entry in entries {
        if superseded.contains(&entry.id)
            || entry.parent.is_some_and(|parent| undone.contains(&parent))
        {
            undone.insert(entry.id);
        }
    }
    // Whatever the newest record descends from is in use, however it looks.
    let parents: HashMap<u64, Option<u64>> = entries.iter().map(|e| (e.id, e.parent)).collect();
    let mut at = entries.last().map(|entry| entry.id);
    for _ in 0..entries.len() {
        let Some(id) = at else {
            break;
        };
        undone.remove(&id);
        at = parents.get(&id).copied().flatten();
    }
    undone
}

/// The custom title, else Claude's own, else the first prompt.
fn title(scans: &[Scan]) -> Option<String> {
    let custom = scans
        .iter()
        .rev()
        .find_map(|scan| scan.custom_title.clone());
    let ai = || scans.iter().rev().find_map(|scan| scan.ai_title.clone());
    let summary = || {
        scans.iter().find_map(|scan| {
            scan.summaries
                .iter()
                .rev()
                .find(|(leaf, _)| scan.ids.contains(leaf))
                .map(|(_, summary)| summary.clone())
        })
    };
    let prompt = || scans.iter().find_map(|scan| scan.first_prompt.clone());
    custom.or_else(ai).or_else(summary).or_else(prompt)
}

/// The text of a prompt the user typed, if this record is one.
fn typed_prompt(record: &Value) -> Option<String> {
    if record["type"] != "user" || record["isMeta"] == true || record["isCompactSummary"] == true {
        return None;
    }
    let texts: Vec<&str> = match &record["message"]["content"] {
        Value::String(text) => vec![text.as_str()],
        Value::Array(blocks) => {
            if blocks.iter().any(|block| block["type"] == "tool_result") {
                return None;
            }
            blocks
                .iter()
                .filter_map(|block| block["text"].as_str())
                .collect()
        }
        _ => return None,
    };
    texts
        .into_iter()
        .map(strip_reminders)
        .find(|text| {
            !text.is_empty() && !text.starts_with('<') && !text.starts_with("[Request interrupted")
        })
        .map(str::to_string)
}

/// Drops the `<system-reminder>` blocks Claude Code puts before and after
/// messages and tool output; they carry instructions, not conversation.
fn strip_reminders(mut text: &str) -> &str {
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    loop {
        let trimmed = text.trim();
        if let Some(rest) = trimmed.strip_prefix(OPEN)
            && let Some(end) = rest.find(CLOSE)
        {
            text = &rest[end + CLOSE.len()..];
        } else if trimmed.ends_with(CLOSE)
            && let Some(start) = trimmed.rfind(OPEN)
        {
            text = &trimmed[..start];
        } else {
            return trimmed;
        }
    }
}

/// The text of a string or of a list of content blocks; images are left out.
/// Blocks are joined with no separator: they are one content value, and a
/// separator would split a secret that straddles two blocks where no
/// redaction rule could see it whole (M3).
fn block_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// What is between `<name>` and `</name>`.
fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&format!("</{name}>"))?;
    Some(&text[start..start + end])
}

fn is_instruction_file(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| INSTRUCTION_FILES.contains(&name))
}

fn hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// A tool call seen earlier in the file.
struct Call {
    name: String,
    /// Its result would repeat the text of an instruction file.
    on_instructions: bool,
}

/// The second pass over one file.
struct Reader<'a> {
    file: usize,
    scan: &'a Scan,
    calls: HashMap<String, Call>,
    steering: HashMap<u64, u32>,
    /// Messages emitted from this file's passes, against the session cap.
    emitted: usize,
}

/// Where a record is and what it says about itself.
struct At<'a> {
    id: Option<&'a str>,
    line: u64,
    created_at: Option<i64>,
    undone: bool,
}

impl Reader<'_> {
    fn record(&mut self, line: u64, record: &Value, sink: &mut dyn Sink) -> Result<()> {
        // Only possible if the file was rewritten since the first pass.
        if let Some(cwd) = record["cwd"].as_str()
            && !self.scan.cwds.contains(cwd)
        {
            sink.cwd(cwd)?;
        }
        let id = record["uuid"].as_str();
        let at = At {
            id,
            line,
            created_at: record["timestamp"].as_str().and_then(time::parse),
            undone: id.is_some_and(|id| self.scan.undone.contains(&hash(id))),
        };
        match record["type"].as_str() {
            Some("user") => self.user(&at, record, sink),
            Some("assistant") => self.assistant(&at, record, sink),
            Some("attachment") => self.attachment(&at, record, sink),
            Some("queue-operation") => self.queue(&at, record, sink),
            _ => Ok(()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit(
        &mut self,
        at: &At,
        block: usize,
        role: Role,
        kind: Kind,
        tool_name: Option<&str>,
        content: Content,
        sink: &mut dyn Sink,
    ) -> Result<()> {
        ensure!(
            self.emitted < MAX_MESSAGES_PER_SESSION,
            "session limit: too many messages"
        );
        let id = at.id.map(|id| match block {
            0 => id.to_string(),
            n => format!("{id}#{n}"),
        });
        self.emitted += 1;
        sink.message(Message {
            id,
            position: (self.file, at.line, block),
            role,
            kind,
            tool_name: tool_name.map(str::to_string),
            content,
            created_at: at.created_at,
            undone: at.undone,
        })
    }

    fn user(&mut self, at: &At, record: &Value, sink: &mut dyn Sink) -> Result<()> {
        // Caveats, skill texts and other things Claude Code wrote for the model.
        if record["isMeta"] == true {
            return Ok(());
        }
        let content = &record["message"]["content"];
        if record["isCompactSummary"] == true {
            let text = Content::Text(block_text(content));
            return self.emit(at, 0, Role::System, Kind::Text, None, text, sink);
        }
        match content {
            Value::String(text) => self.user_text(at, 0, text, sink),
            Value::Array(blocks) => {
                for (index, block) in blocks.iter().enumerate() {
                    match block["type"].as_str() {
                        Some("text") => {
                            let text = block["text"].as_str().unwrap_or_default();
                            self.user_text(at, index, text, sink)?;
                        }
                        Some("tool_result") => self.tool_result(at, index, block, sink)?,
                        _ => {}
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Text in a user record: a prompt, a command, or something injected.
    fn user_text(&mut self, at: &At, block: usize, text: &str, sink: &mut dyn Sink) -> Result<()> {
        let text = strip_reminders(text);
        if text.is_empty()
            || text.starts_with("<local-command-stdout>")
            || text.starts_with("<local-command-stderr>")
        {
            return Ok(());
        }
        let command = if text.starts_with("<command-name>") || text.starts_with("<command-message>")
        {
            tag(text, "command-name")
        } else {
            None
        };
        let (role, kind, tool, text) = if let Some(command) = command {
            let args = tag(text, "command-args").unwrap_or_default();
            let line = format!("{command} {args}").trim().to_string();
            (Role::User, Kind::Text, None, line)
        } else if text.starts_with("<bash-input>") {
            let command = tag(text, "bash-input").unwrap_or_default();
            (Role::User, Kind::Text, None, format!("! {command}"))
        } else if text.starts_with("<bash-stdout>") || text.starts_with("<bash-stderr>") {
            let output: Vec<&str> = ["bash-stdout", "bash-stderr"]
                .into_iter()
                .filter_map(|name| tag(text, name))
                .filter(|part| !part.is_empty())
                .collect();
            (
                Role::Tool,
                Kind::ToolResult,
                Some("Bash"),
                output.join("\n"),
            )
        } else if text.starts_with("<task-notification>") || text.starts_with("<teammate-message") {
            (Role::System, Kind::Text, None, text.to_string())
        } else {
            (Role::User, Kind::Text, None, text.to_string())
        };
        self.emit(at, block, role, kind, tool, Content::Text(text), sink)
    }

    fn tool_result(
        &mut self,
        at: &At,
        block: usize,
        result: &Value,
        sink: &mut dyn Sink,
    ) -> Result<()> {
        let (on_instructions, tool) = result["tool_use_id"]
            .as_str()
            .and_then(|id| self.calls.get(id))
            .map_or((false, None), |call| {
                (call.on_instructions, Some(call.name.clone()))
            });
        if on_instructions {
            return Ok(());
        }
        let text = block_text(&result["content"]);
        let text = Content::Text(strip_reminders(&text).to_string());
        self.emit(
            at,
            block,
            Role::Tool,
            Kind::ToolResult,
            tool.as_deref(),
            text,
            sink,
        )
    }

    fn assistant(&mut self, at: &At, record: &Value, sink: &mut dyn Sink) -> Result<()> {
        let message = &record["message"];
        // Placeholders and API errors that Claude Code writes itself.
        if message["model"] == "<synthetic>" {
            return Ok(());
        }
        match &message["content"] {
            Value::String(text) => {
                let text = Content::Text(text.clone());
                self.emit(at, 0, Role::Assistant, Kind::Text, None, text, sink)
            }
            Value::Array(blocks) => {
                for (index, block) in blocks.iter().enumerate() {
                    match block["type"].as_str() {
                        Some("text") => {
                            let text = block["text"].as_str().unwrap_or_default().to_string();
                            let text = Content::Text(text);
                            self.emit(at, index, Role::Assistant, Kind::Text, None, text, sink)?;
                        }
                        Some("tool_use" | "server_tool_use") => {
                            self.tool_call(at, index, block, sink)?;
                        }
                        // Thinking, and results of server-side tools.
                        _ => {}
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn tool_call(
        &mut self,
        at: &At,
        block: usize,
        call: &Value,
        sink: &mut dyn Sink,
    ) -> Result<()> {
        let name = call["name"].as_str().unwrap_or("tool");
        let input = &call["input"];
        let path = input["file_path"]
            .as_str()
            .or_else(|| input["notebook_path"].as_str());
        let action = match name {
            "Read" | "NotebookRead" => Some(Action::Read),
            "Write" => Some(Action::Write),
            "Edit" | "MultiEdit" | "NotebookEdit" => Some(Action::Edit),
            _ => None,
        };
        let instructions = action.is_some() && path.is_some_and(is_instruction_file);
        if let (Some(path), Some(action)) = (path, action) {
            sink.file(FileTouch {
                path: PathBuf::from(path),
                action,
            })?;
        }
        if let Some(id) = call["id"].as_str() {
            let entry = Call {
                name: name.to_string(),
                on_instructions: instructions,
            };
            self.calls.insert(id.to_string(), entry);
        }
        // An edit to an instruction file carries its text: keep only the path.
        let input = if instructions {
            serde_json::json!({ "file_path": path })
        } else {
            input.clone()
        };
        let content = Content::Json(input);
        self.emit(
            at,
            block,
            Role::Assistant,
            Kind::ToolCall,
            Some(name),
            content,
            sink,
        )
    }

    fn attachment(&mut self, at: &At, record: &Value, sink: &mut dyn Sink) -> Result<()> {
        let attachment = &record["attachment"];
        // Other attachments are files, listings and instructions that Claude
        // Code adds itself. This one is a prompt typed while it was working.
        if attachment["type"] != "queued_command" {
            return Ok(());
        }
        let role = if attachment["commandMode"] == "task-notification" {
            Role::System
        } else {
            Role::User
        };
        let text = block_text(&attachment["prompt"]);
        let text = Content::Text(strip_reminders(&text).to_string());
        self.emit(at, 0, role, Kind::Text, None, text, sink)
    }

    /// Older versions recorded a prompt typed mid-turn only as its removal from
    /// the queue. Newer ones write an attachment too, which is preferred.
    fn queue(&mut self, at: &At, record: &Value, sink: &mut dyn Sink) -> Result<()> {
        if record["operation"] != "remove" {
            return Ok(());
        }
        let text = block_text(&record["content"]);
        let text = strip_reminders(&text);
        if let Some(left) = self.steering.get_mut(&hash(text))
            && *left > 0
        {
            *left -= 1;
            return Ok(());
        }
        let content = Content::Text(text.to_string());
        self.emit(at, 0, Role::User, Kind::Text, None, content, sink)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;

    #[derive(Default)]
    struct Collect {
        cwds: Vec<String>,
        messages: Vec<Message>,
        files: Vec<FileTouch>,
    }

    impl Sink for Collect {
        fn cwd(&mut self, dir: &str) -> Result<()> {
            assert!(self.messages.is_empty(), "directories come first");
            self.cwds.push(dir.to_string());
            Ok(())
        }
        fn message(&mut self, message: Message) -> Result<()> {
            self.messages.push(message);
            Ok(())
        }
        fn file(&mut self, touch: FileTouch) -> Result<()> {
            self.files.push(touch);
            Ok(())
        }
    }

    /// Loads `records` as one session file.
    fn load(records: &[Value]) -> (Collect, Loaded) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        let text: String = records.iter().map(|r| r.to_string() + "\n").collect();
        fs::write(&path, text).unwrap();
        let sessions = ClaudeCode.list(&[path]).unwrap().sessions;
        let mut sink = Collect::default();
        let loaded = ClaudeCode
            .load(
                &sessions[0],
                &mut sink,
                Instant::now() + std::time::Duration::from_secs(60),
            )
            .unwrap();
        (sink, loaded)
    }

    fn user(uuid: &str, parent: Option<&str>, content: Value) -> Value {
        json!({"type": "user", "uuid": uuid, "parentUuid": parent, "cwd": "/p",
               "message": {"role": "user", "content": content}})
    }

    fn assistant(uuid: &str, parent: &str, block: Value) -> Value {
        json!({"type": "assistant", "uuid": uuid, "parentUuid": parent, "cwd": "/p",
               "message": {"role": "assistant", "content": [block]}})
    }

    /// (role, kind, text) of each message.
    fn lines(sink: &Collect) -> Vec<(Role, Kind, String)> {
        sink.messages
            .iter()
            .map(|m| {
                let text = match &m.content {
                    Content::Text(text) => text.clone(),
                    Content::Json(value) => value.to_string(),
                };
                (m.role, m.kind, text)
            })
            .collect()
    }

    #[test]
    fn keeps_the_conversation_and_drops_the_rest() {
        let reminder = "<system-reminder>\nFollow CLAUDE.md\n</system-reminder>";
        let (sink, loaded) = load(&[
            json!({"type": "system", "uuid": "s", "content": "SYSTEM"}),
            json!({"type": "user", "uuid": "m", "isMeta": true, "cwd": "/p",
                   "message": {"content": "Caveat: META"}}),
            user("u1", None, json!(format!("{reminder}\nFix the build"))),
            assistant(
                "a1",
                "u1",
                json!({"type": "thinking", "thinking": "THOUGHT"}),
            ),
            assistant("a2", "a1", json!({"type": "text", "text": "Reading."})),
            assistant(
                "a3",
                "a2",
                json!({"type": "tool_use", "id": "t1", "name": "Read",
                                         "input": {"file_path": "/p/CLAUDE.md"}}),
            ),
            user(
                "u2",
                Some("a3"),
                json!([{"type": "tool_result", "tool_use_id": "t1",
                                           "content": "INSTRUCTIONS"}]),
            ),
            assistant(
                "a4",
                "u2",
                json!({"type": "tool_use", "id": "t2", "name": "Bash",
                                         "input": {"command": "make"}}),
            ),
            user(
                "u3",
                Some("a4"),
                json!([{"type": "tool_result", "tool_use_id": "t2",
                "content": [{"type": "text", "text": format!("ok\n{reminder}")},
                            {"type": "image", "source": {"data": "AAAA"}}]}]),
            ),
            user(
                "u4",
                Some("u3"),
                json!("<command-name>/model</command-name>\n<command-args>opus</command-args>"),
            ),
            user(
                "u5",
                Some("u4"),
                json!("<local-command-stdout>SET</local-command-stdout>"),
            ),
            json!({"type": "attachment", "uuid": "x", "parentUuid": "u5", "cwd": "/p",
                   "attachment": {"type": "nested_memory", "content": "MEMORY"}}),
            json!({"type": "assistant", "uuid": "e", "cwd": "/p",
                   "message": {"model": "<synthetic>", "content": [{"type": "text", "text": "API Error"}]}}),
        ]);
        use Kind::{Text, ToolCall, ToolResult};
        use Role::{Assistant, Tool, User};
        assert_eq!(
            lines(&sink),
            [
                (User, Text, "Fix the build".into()),
                (Assistant, Text, "Reading.".into()),
                (
                    Assistant,
                    ToolCall,
                    r#"{"file_path":"/p/CLAUDE.md"}"#.into()
                ),
                (Assistant, ToolCall, r#"{"command":"make"}"#.into()),
                (Tool, ToolResult, "ok".into()),
                (User, Text, "/model opus".into()),
            ]
        );
        assert_eq!(sink.messages[4].tool_name.as_deref(), Some("Bash"));
        assert_eq!(sink.messages[0].id.as_deref(), Some("u1"));
        assert_eq!(loaded.title.as_deref(), Some("Fix the build"));
        assert_eq!(sink.files.len(), 1);
        assert_eq!(sink.cwds, ["/p"]);
    }

    #[test]
    fn instruction_files_are_named_but_not_copied() {
        let call = json!({"type": "tool_use", "id": "t1", "name": "Edit",
                          "input": {"file_path": "/p/AGENTS.md", "new_string": "RULES"}});
        // An edit's result quotes the file.
        let result = json!([{"type": "tool_result", "tool_use_id": "t1", "content": "1 RULES"}]);
        let (sink, _) = load(&[
            user("u1", None, json!("go")),
            assistant("a1", "u1", call),
            user("u2", Some("a1"), result),
        ]);
        let texts: Vec<String> = lines(&sink).into_iter().map(|l| l.2).collect();
        assert_eq!(texts, ["go", r#"{"file_path":"/p/AGENTS.md"}"#]);
    }

    #[test]
    fn a_prompt_typed_mid_turn_is_stored_once() {
        let (sink, _) = load(&[
            user("u1", None, json!("go")),
            json!({"type": "queue-operation", "operation": "enqueue", "content": "and tests"}),
            json!({"type": "attachment", "uuid": "q", "parentUuid": "u1",
                   "attachment": {"type": "queued_command", "prompt": "and tests"}}),
            json!({"type": "queue-operation", "operation": "remove", "content": "and tests"}),
            // Older versions wrote only the removal.
            json!({"type": "queue-operation", "operation": "remove", "content": "then docs"}),
        ]);
        let texts: Vec<String> = lines(&sink).into_iter().map(|l| l.2).collect();
        assert_eq!(texts, ["go", "and tests", "then docs"]);
        assert_eq!(sink.messages[2].id, None);
    }

    #[test]
    fn rewound_branches_are_marked() {
        let text = |t: &str| json!({"type": "text", "text": t});
        let call = |id: &str| json!({"type": "tool_use", "id": id, "name": "Bash", "input": {}});
        let result = |id: &str| json!([{"type": "tool_result", "tool_use_id": id, "content": id}]);
        let (sink, _) = load(&[
            user("u1", None, json!("start")),
            assistant("a1", "u1", text("ok")),
            user("u2", Some("a1"), json!("first try")),
            assistant("a2", "u2", text("tried")),
            // Back to a1 with a different prompt.
            user("u3", Some("a1"), json!("second try")),
            // Two tools at once also branch, and must not count.
            assistant("c1", "u3", call("t1")),
            assistant("c2", "c1", call("t2")),
            user("r1", Some("c1"), result("t1")),
            user("r2", Some("c2"), result("t2")),
            assistant("a3", "r2", text("done")),
        ]);
        let undone: Vec<bool> = sink.messages.iter().map(|m| m.undone).collect();
        assert_eq!(
            undone,
            [
                false, false, true, true, false, false, false, false, false, false
            ]
        );
    }

    #[test]
    fn titles_prefer_what_the_user_chose() {
        let prompt = user("u1", None, json!("the first prompt"));
        let summary = json!({"type": "summary", "summary": "Summarised", "leafUuid": "u1"});
        let ai = json!({"type": "ai-title", "aiTitle": "By Claude"});
        let custom = json!({"type": "custom-title", "customTitle": "By me"});
        let title = |records: &[Value]| load(records).1.title.unwrap();
        assert_eq!(title(std::slice::from_ref(&prompt)), "the first prompt");
        assert_eq!(title(&[prompt.clone(), summary.clone()]), "Summarised");
        assert_eq!(
            title(&[prompt.clone(), summary.clone(), ai.clone()]),
            "By Claude"
        );
        assert_eq!(title(&[custom, prompt, summary, ai]), "By me");
    }

    #[test]
    fn oversized_records_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        let huge = "x".repeat(MAX_RECORD as usize);
        let good = user("u1", None, json!("kept"));
        fs::write(&path, format!("{{\"a\": \"{huge}\"}}\n{good}\n")).unwrap();
        let sessions = ClaudeCode.list(&[path]).unwrap().sessions;
        let mut sink = Collect::default();
        let loaded = ClaudeCode
            .load(
                &sessions[0],
                &mut sink,
                Instant::now() + std::time::Duration::from_secs(60),
            )
            .unwrap();
        assert_eq!(sink.messages.len(), 1);
        assert_eq!(loaded.skipped, 1);
        assert_eq!(loaded.skipped_at.as_deref(), Some("line 1"));
    }

    #[test]
    fn names_sessions_and_subagents() {
        let id = |path: &str| identify(Path::new(path));
        let some = |id: &str, parent: &str| Some((id.to_string(), Some(parent.to_string())));
        assert_eq!(id("/c/p/s1.jsonl"), Some(("s1".to_string(), None)));
        assert_eq!(id("/c/p/s1/subagents/agent-a.jsonl"), some("s1/a", "s1"));
        assert_eq!(
            id("/c/p/s1/subagents/workflows/w1/agent-b.jsonl"),
            some("s1/b", "s1")
        );
        assert_eq!(id("/c/p/s1/subagents/workflows/w1/journal.jsonl"), None);
    }

    #[test]
    fn a_broken_line_is_counted_and_an_unfinished_last_line_defers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        let good = user("u1", None, json!("kept")).to_string();
        fs::write(&path, format!("{good}\n{{broken\n\n{{\"type\": \"us")).unwrap();
        let sessions = ClaudeCode.list(&[path]).unwrap().sessions;
        let mut sink = Collect::default();
        // The unterminated tail may still be being written: nothing is
        // published from it, the whole load is deferred.
        let error = ClaudeCode
            .load(
                &sessions[0],
                &mut sink,
                Instant::now() + std::time::Duration::from_secs(60),
            )
            .unwrap_err();
        assert!(error.to_string().contains("unfinished"), "{error}");
    }

    #[test]
    fn a_broken_complete_line_is_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        let good = user("u1", None, json!("kept")).to_string();
        fs::write(&path, format!("{good}\n{{broken\n")).unwrap();
        let sessions = ClaudeCode.list(&[path]).unwrap().sessions;
        let mut sink = Collect::default();
        let loaded = ClaudeCode
            .load(
                &sessions[0],
                &mut sink,
                Instant::now() + std::time::Duration::from_secs(60),
            )
            .unwrap();
        assert_eq!(sink.messages.len(), 1);
        assert_eq!(loaded.skipped, 1);
        assert_eq!(loaded.skipped_at.as_deref(), Some("line 2"));
    }

    #[test]
    fn a_symlinked_source_is_never_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        fs::write(&path, "{}\n").unwrap();
        let link = dir.path().join("s2.jsonl");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let listed = ClaudeCode.list(std::slice::from_ref(&link)).unwrap();
        let sessions = listed.sessions;
        assert!(sessions.is_empty(), "a link is not a source: {sessions:?}");
        // Skipped, but loudly: the session it names, with the reason (H1/M2).
        assert_eq!(listed.skipped.len(), 1, "{listed:?}");
        assert_eq!(listed.skipped[0].external_id.as_deref(), Some("s2"));
        assert!(!listed.skipped[0].reason.is_empty());
        assert!(open_stable(&link).is_err());
    }

    #[test]
    fn an_oversized_line_is_drained_and_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        let good = user("u1", None, json!("kept")).to_string();
        let huge = "x".repeat((MAX_RECORD + 1024) as usize);
        fs::write(&path, format!("{huge}\n{good}\n")).unwrap();
        let sessions = ClaudeCode.list(&[path]).unwrap().sessions;
        let mut sink = Collect::default();
        let loaded = ClaudeCode
            .load(
                &sessions[0],
                &mut sink,
                Instant::now() + std::time::Duration::from_secs(60),
            )
            .unwrap();
        assert_eq!(sink.messages.len(), 1, "the next line is still read");
        assert_eq!(loaded.skipped, 1);
    }

    #[test]
    fn block_text_joins_blocks_without_a_separator() {
        // One content value split across blocks stays one string, so a
        // secret straddling the boundary is whole when redaction sees it.
        let content = json!([
            {"type": "text", "text": "ghp_part1"},
            {"type": "image", "source": {"data": "AAAA"}},
            {"type": "text", "text": "part2"},
        ]);
        assert_eq!(block_text(&content), "ghp_part1part2");
        assert_eq!(block_text(&json!("plain")), "plain");
    }

    #[test]
    fn json_limits_reject_deep_wide_and_many_block_records() {
        let mut deep = json!("leaf");
        for _ in 0..MAX_JSON_DEPTH + 2 {
            deep = json!([deep]);
        }
        assert!(!within_limits(&deep));

        let wide = json!({"data": vec![0; MAX_JSON_NODES + 1]});
        assert!(!within_limits(&wide));

        let many = json!({"content": vec![json!({"type": "text"}); MAX_BLOCKS_PER_RECORD + 1]});
        assert!(!within_limits(&many));

        assert!(within_limits(
            &json!({"content": [{"type": "text", "text": "hi"}]})
        ));
    }
}
