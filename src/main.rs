use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use memoryd::config::{self, Config};
use memoryd::db::Store;
use memoryd::paths::{self, process_env};
use memoryd::registry::{self, Registry};

/// Shared, local memory for AI coding agents.
#[derive(Parser)]
#[command(name = "memoryd", version, about)]
struct Cli {
    /// Config file; registry.toml is read from the same folder
    /// [default: ~/.config/memoryd/config.toml]
    #[arg(long, global = true, env = "MEMORYD_CONFIG", value_name = "FILE")]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create the config files and the database
    Init,
    /// Show where things are and what has been ingested
    Status,
    /// List the tool registry, with paths expanded for this machine
    Tools,
    /// Ingest new and changed sessions (stage 2)
    Scan,
    /// Run the background watcher (stage 6)
    Watch,
    /// Serve the MCP tools over stdio (stage 4)
    Serve,
    /// Export memory and push it to git (stage 8)
    Backup,
    /// Rebuild the database from a backup repository (stage 8)
    Restore,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        // `memoryd tools | head` closing the pipe is not an error.
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("memoryd: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let config_file = match cli.config {
        Some(path) => path,
        None => paths::config_dir(&process_env)?.join("config.toml"),
    };
    let registry_file = config_file.with_file_name("registry.toml");
    let out = &mut io::stdout().lock();
    match cli.command {
        Command::Init => init(out, &config_file, &registry_file),
        Command::Status => status(out, &config_file, &registry_file),
        Command::Tools => tools(out, &registry_file),
        Command::Scan => later("scan", 2),
        Command::Serve => later("serve", 4),
        Command::Watch => later("watch", 6),
        Command::Backup => later("backup", 8),
        Command::Restore => later("restore", 8),
    }
}

fn later(command: &str, stage: u8) -> Result<()> {
    bail!("`{command}` is not built yet; it arrives in stage {stage}")
}

fn init(out: &mut impl Write, config_file: &Path, registry_file: &Path) -> Result<()> {
    if let Some(dir) = config_file.parent() {
        paths::create_private_dir(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let templates = [
        (config_file, config::TEMPLATE),
        (registry_file, registry::TEMPLATE),
    ];
    for (path, template) in templates {
        let verb = if write_new(path, template)? {
            "created"
        } else {
            "kept   "
        };
        writeln!(out, "{verb}  {}", path.display())?;
    }
    let config = Config::load(config_file)?;
    let registry = Registry::load(registry_file)?;
    let database = config.database_path(&process_env)?;
    let store = Store::open(&database)?;
    let version = store.schema_version()?;
    writeln!(out, "database {} (schema v{version})", database.display())?;
    writeln!(out, "registry {} tools", registry.tools.len())?;
    writeln!(out, "Finding and ingesting sessions arrives in stage 2.")?;
    Ok(())
}

/// Writes `contents` to a new owner-only file; an existing file is left alone.
fn write_new(path: &Path, contents: &str) -> Result<bool> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path);
    match file {
        Ok(mut file) => {
            file.write_all(contents.as_bytes())?;
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e).with_context(|| format!("writing {}", path.display())),
    }
}

fn status(out: &mut impl Write, config_file: &Path, registry_file: &Path) -> Result<()> {
    let config = Config::load(config_file)?;
    let registry = Registry::load(registry_file)?;
    let database = config.database_path(&process_env)?;
    let enabled = registry.tools.iter().filter(|tool| tool.enabled).count();
    let missing = if config_file.exists() {
        ""
    } else {
        " (not created; run `memoryd init`)"
    };
    writeln!(out, "config    {}{missing}", config_file.display())?;
    writeln!(
        out,
        "tools     {enabled} enabled (detection arrives in stage 2)"
    )?;
    if !database.exists() {
        writeln!(
            out,
            "database  {} (not created; run `memoryd init`)",
            database.display()
        )?;
        return Ok(());
    }
    let store = Store::open(&database)?;
    let version = store.schema_version()?;
    let n = store.counts()?;
    writeln!(out, "database  {} (schema v{version})", database.display())?;
    writeln!(
        out,
        "sessions  {} from {} sources, {} messages, {} summarized",
        n.sessions, n.sources, n.messages, n.summaries
    )?;
    writeln!(out, "projects  {} ({} notes)", n.projects, n.notes)?;
    let scanned = store.state("last_scan_at")?;
    writeln!(out, "scanned   {}", scanned.as_deref().unwrap_or("never"))?;
    let backup = store.state("last_backup_at")?;
    writeln!(out, "backup    {}", backup.as_deref().unwrap_or("never"))?;
    Ok(())
}

fn tools(out: &mut impl Write, registry_file: &Path) -> Result<()> {
    let registry = Registry::load(registry_file)?;
    for tool in &registry.tools {
        let off = if tool.enabled { "" } else { "  (disabled)" };
        writeln!(out, "{:<13} {} [{}]{off}", tool.id, tool.name, tool.format)?;
        for (raw, pattern) in tool.session_patterns(&process_env)? {
            match pattern {
                Some(pattern) => writeln!(out, "    {pattern}")?,
                None => writeln!(out, "    {raw}  (skipped: variable not set)")?,
            }
        }
        if !tool.exclude.is_empty() {
            writeln!(out, "    except {}", tool.exclude.join(", "))?;
        }
    }
    Ok(())
}
