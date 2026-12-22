//! Adapters turn one tool's on-disk format into the common schema.
//!
//! One file per format. Adapters only read, and the ingest loop catches their
//! errors and panics, so a broken adapter cannot stop the others. The first one
//! (Claude Code) arrives in stage 2.

use std::path::{Path, PathBuf};

use anyhow::Result;

pub trait Adapter: Send + Sync {
    /// The registry `format` this adapter reads.
    fn format(&self) -> &'static str;

    /// Bump when parsing changes, so unchanged files are ingested again.
    fn version(&self) -> u32;

    /// Files besides `primary` that belong to the same source unit (sidecar
    /// files, SQLite `-wal`). A change to any of them means a re-read.
    fn companions(&self, _primary: &Path) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Parses one source unit. SQLite-backed tools return many sessions.
    fn parse(&self, primary: &Path) -> Result<Vec<ParsedSession>>;
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedSession {
    /// The tool's own session id, stable even if the file moves.
    pub external_id: String,
    pub parent_external_id: Option<String>,
    pub cwd: Option<PathBuf>,
    pub title: Option<String>,
    /// Unix milliseconds.
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub messages: Vec<Message>,
    pub files: Vec<FileTouch>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: Role,
    pub kind: Kind,
    pub tool_name: Option<String>,
    pub content: String,
    pub created_at: Option<i64>,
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
