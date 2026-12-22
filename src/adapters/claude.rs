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
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use super::{Action, Adapter, Content, FileTouch, Kind, Loaded, Message, Role, SessionRef, Sink};
use crate::time;

/// Longer lines are skipped and counted.
const MAX_RECORD: u64 = 32 * 1024 * 1024;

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

    fn list(&self, files: &[PathBuf]) -> Result<Vec<SessionRef>> {
        let mut sessions: BTreeMap<String, SessionRef> = BTreeMap::new();
        for path in files {
            // A file that vanishes while we look is simply gone.
            let Ok(meta) = fs::metadata(path) else {
                continue;
            };
            let Some((id, parent)) = identify(path) else {
                continue;
            };
            let session = sessions.entry(id.clone()).or_insert_with(|| SessionRef {
                external_id: id,
                parent_external_id: parent,
                files: Vec::new(),
                fingerprint: String::new(),
            });
            session.files.push(path.clone());
            writeln!(
                session.fingerprint,
                "{}\0{}\0{}.{}",
                path.display(),
                meta.size(),
                meta.mtime(),
                meta.mtime_nsec()
            )?;
        }
        Ok(sessions.into_values().collect())
    }

    fn load(&self, session: &SessionRef, sink: &mut dyn Sink) -> Result<Loaded> {
        // Every file is scanned, reporting its directories, before the first
        // message of any of them.
        let scans = session
            .files
            .iter()
            .map(|path| Scan::read(path, sink))
            .collect::<Result<Vec<_>>>()?;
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
            };
            let skips = for_each_record(path, scan.len, |line, record| {
                reader.record(line, &record, sink)
            })?;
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
    let file = File::open(path).ok()?;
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

/// Calls `each` with every record in the first `len` bytes of `path`, one line
/// at a time.
fn for_each_record(
    path: &Path,
    len: u64,
    mut each: impl FnMut(u64, Value) -> Result<()>,
) -> Result<Skips> {
    let context = || format!("reading {}", path.display());
    let file = File::open(path).with_context(context)?;
    let mut reader = BufReader::new(file.take(len));
    let mut buffer = Vec::new();
    let mut skips = Skips::default();
    let mut number = 0;
    loop {
        buffer.clear();
        let read = (&mut reader)
            .take(MAX_RECORD + 1)
            .read_until(b'\n', &mut buffer)
            .with_context(context)?;
        if read == 0 {
            return Ok(skips);
        }
        number += 1;
        let complete = buffer.ends_with(b"\n");
        if !complete && buffer.len() as u64 > MAX_RECORD {
            reader.skip_until(b'\n').with_context(context)?;
            skips.add(number);
            continue;
        }
        let line = buffer.trim_ascii();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<Value>(line) {
            Ok(record) => each(number, record)?,
            // A last line without a newline is still being written.
            Err(_) if !complete => {}
            Err(_) => skips.add(number),
        }
    }
}

/// What the whole file says, needed before its first message is stored.
#[derive(Default)]
struct Scan {
    /// Bytes read; the second pass reads the same ones.
    len: u64,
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
    fn read(path: &Path, sink: &mut dyn Sink) -> Result<Scan> {
        let len = fs::metadata(path)
            .with_context(|| format!("reading {}", path.display()))?
            .len();
        let mut scan = Scan {
            len,
            ..Scan::default()
        };
        let mut entries = Vec::new();
        for_each_record(path, len, |_, record| {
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
fn block_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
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
        &self,
        at: &At,
        block: usize,
        role: Role,
        kind: Kind,
        tool_name: Option<&str>,
        content: Content,
        sink: &mut dyn Sink,
    ) -> Result<()> {
        let id = at.id.map(|id| match block {
            0 => id.to_string(),
            n => format!("{id}#{n}"),
        });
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
    fn user_text(&self, at: &At, block: usize, text: &str, sink: &mut dyn Sink) -> Result<()> {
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
        &self,
        at: &At,
        block: usize,
        result: &Value,
        sink: &mut dyn Sink,
    ) -> Result<()> {
        let call = result["tool_use_id"]
            .as_str()
            .and_then(|id| self.calls.get(id));
        if call.is_some_and(|call| call.on_instructions) {
            return Ok(());
        }
        let text = block_text(&result["content"]);
        let text = Content::Text(strip_reminders(&text).to_string());
        let tool = call.map(|call| call.name.as_str());
        self.emit(at, block, Role::Tool, Kind::ToolResult, tool, text, sink)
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

    fn attachment(&self, at: &At, record: &Value, sink: &mut dyn Sink) -> Result<()> {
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
        let sessions = ClaudeCode.list(&[path]).unwrap();
        let mut sink = Collect::default();
        let loaded = ClaudeCode.load(&sessions[0], &mut sink).unwrap();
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
        let sessions = ClaudeCode.list(&[path]).unwrap();
        let mut sink = Collect::default();
        let loaded = ClaudeCode.load(&sessions[0], &mut sink).unwrap();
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
    fn broken_lines_are_counted_and_the_unfinished_one_waits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        let good = user("u1", None, json!("kept")).to_string();
        fs::write(&path, format!("{good}\n{{broken\n\n{{\"type\": \"us")).unwrap();
        let sessions = ClaudeCode.list(&[path]).unwrap();
        let mut sink = Collect::default();
        let loaded = ClaudeCode.load(&sessions[0], &mut sink).unwrap();
        assert_eq!(sink.messages.len(), 1);
        assert_eq!(loaded.skipped, 1);
        assert_eq!(loaded.skipped_at.as_deref(), Some("line 2"));
    }
}
