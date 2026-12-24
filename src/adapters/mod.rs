//! Adapters turn one tool's on-disk format into the common schema.
//!
//! One file per format. Adapters only read, and `sync` catches their errors and
//! panics, so a broken adapter cannot stop the others.

pub mod claude;
pub mod sqlite;

use std::path::PathBuf;
use std::time::Instant;

use anyhow::Result;

pub trait Adapter: Send + Sync {
    /// Bump when parsing changes, so unchanged files are ingested again.
    fn version(&self) -> u32;

    /// The sessions in `files`, which are every match of one tool's registry
    /// patterns. Reads no more than it needs to name and fingerprint them.
    /// A file that cannot be bound or opened is never skipped silently: it
    /// comes back in [`Listed::skipped`] with the reason (and its session,
    /// when the path names one), so sync can report it and withhold any
    /// prior snapshot (H1/M2).
    fn list(&self, files: &[PathBuf]) -> Result<Listed>;

    /// Reads one session, handing each message to `sink` as it is read.
    /// `deadline` bounds this one attempt: adapters must stop (and be
    /// withheld) rather than run past it.
    fn load(&self, session: &SessionRef, sink: &mut dyn Sink, deadline: Instant) -> Result<Loaded>;
}

/// The adapter for a registry `format`, if there is one yet.
pub fn for_format(format: &str) -> Option<&'static dyn Adapter> {
    match format {
        "claude-jsonl" => Some(&claude::ClaudeCode),
        _ => None,
    }
}

/// What `list` found: the sessions it could fingerprint, and every file it
/// had to skip, with why.
#[derive(Debug, Default, PartialEq)]
pub struct Listed {
    pub sessions: Vec<SessionRef>,
    pub skipped: Vec<SkippedSource>,
}

/// One source file `list` could not read. `reason` names positions only,
/// never file content.
#[derive(Debug, Clone, PartialEq)]
pub struct SkippedSource {
    pub path: PathBuf,
    pub reason: String,
    /// The session the path names, when it can be told without reading the
    /// file: sync withholds its prior snapshot so stale text stays hidden.
    pub external_id: Option<String>,
    pub parent_external_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionRef {
    /// The tool's own session id, stable even if the files move.
    pub external_id: String,
    pub parent_external_id: Option<String>,
    pub files: Vec<PathBuf>,
    /// Changes when the session does.
    pub fingerprint: String,
}

/// Receives a session while an adapter reads it.
pub trait Sink {
    /// A directory the session ran in. All of them are reported before the
    /// first message, so an excluded project's text is never written; the
    /// first is where the session started. An error means the session must not
    /// be stored: the adapter stops and returns it.
    fn cwd(&mut self, dir: &str) -> Result<()>;
    fn message(&mut self, message: Message) -> Result<()>;
    fn file(&mut self, touch: FileTouch) -> Result<()>;
}

/// What is known about a session once it has been read.
#[derive(Debug, Default, PartialEq)]
pub struct Loaded {
    pub title: Option<String>,
    /// Records that could not be read.
    pub skipped: u32,
    /// Where the first of them is: a position, never content.
    pub skipped_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// The tool's id for this message, the same in copies of the session.
    pub id: Option<String>,
    /// File, line and block, which identify it when there is no id.
    pub position: (usize, u64, usize),
    pub role: Role,
    pub kind: Kind,
    pub tool_name: Option<String>,
    pub content: Content,
    /// Unix milliseconds.
    pub created_at: Option<i64>,
    /// The user rewound past it.
    pub undone: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    Text(String),
    /// A tool call's arguments.
    Json(serde_json::Value),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileTouch {
    pub path: PathBuf,
    pub action: Action,
}

/// An enum stored as text; the strings match the schema's CHECK constraints.
macro_rules! text_enum {
    ($name:ident { $($variant:ident => $text:literal),+ }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }
        }
    };
}

text_enum!(Role { User => "user", Assistant => "assistant", System => "system", Tool => "tool" });
text_enum!(Kind { Text => "text", Thinking => "thinking", ToolCall => "tool_call", ToolResult => "tool_result" });
text_enum!(Action { Read => "read", Write => "write", Edit => "edit", Delete => "delete" });
