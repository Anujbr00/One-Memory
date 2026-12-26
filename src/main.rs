use std::fmt::Display;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::panic;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};

use memoryd::config::{self, Config};
use memoryd::db::{self, SearchOptions, SessionInfo, Store, policy_epoch};
use memoryd::lock::{self, Lock};
use memoryd::paths::{self, process_env};
use memoryd::redact::Redactor;
use memoryd::registry::{self, Registry};
use memoryd::{mcp, sync, time, web};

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
    /// Read new and changed sessions into memory
    Sync,
    /// Find messages by words or parts of identifiers
    Search(SearchArgs),
    /// Delete sessions from memory for good; with no arguments, list recent ones
    Forget(Forget),
    /// Serve the MCP tools over stdio (stage 2B)
    Serve,
    /// Serve the One Memory dashboard and API on 127.0.0.1
    Web(WebArgs),
}

#[derive(Args)]
struct WebArgs {
    /// TCP port on 127.0.0.1 (0 picks an available port)
    #[arg(long, default_value_t = 0, value_name = "PORT")]
    port: u16,
}

#[derive(Args)]
struct SearchArgs {
    /// Words to find; every word must match, identifier parts count
    #[arg(value_name = "QUERY", required = true)]
    query: Vec<String>,
    /// Most matches to print
    #[arg(long, default_value_t = 20, value_name = "N")]
    limit: usize,
    /// Include messages the user rewound past (kept, but hidden by default)
    #[arg(long)]
    include_undone: bool,
    /// Include tool calls and tool results (hidden by default)
    #[arg(long)]
    include_tools: bool,
    /// Include system rows such as task notifications (hidden by default)
    #[arg(long)]
    include_system: bool,
}

#[derive(Args)]
struct Forget {
    /// Sessions to delete, by id or the start of one
    #[arg(value_name = "SESSION")]
    sessions: Vec<String>,
    /// Delete every session run in this directory or below it
    #[arg(long, value_name = "DIR", conflicts_with = "sessions")]
    dir: Option<PathBuf>,
    /// Also delete other sessions holding copies of their messages
    #[arg(long)]
    copies: bool,
    /// Don't ask for confirmation
    #[arg(long)]
    yes: bool,
}

fn main() -> ExitCode {
    // Panic messages can quote what was being read, so only the place is shown.
    panic::set_hook(Box::new(|info| match info.location() {
        Some(at) => eprintln!("memoryd: internal error at {}:{}", at.file(), at.line()),
        None => eprintln!("memoryd: internal error"),
    }));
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
        Command::Sync => run_sync(out, &config_file, &registry_file),
        Command::Search(args) => search(out, &config_file, &args),
        Command::Forget(args) => forget(out, &config_file, &args),
        Command::Serve => serve(&config_file, &registry_file),
        Command::Web(args) => run_web(&config_file, &registry_file, &args),
    }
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
    let redactor = Redactor::new(&config.privacy.redact_patterns)?;
    sync::record_sources(&store, &registry, &redactor, &process_env)?;
    let version = store.schema_version()?;
    writeln!(out, "database {} (schema v{version})", database.display())?;
    writeln!(out, "registry {} tools", registry.tools.len())?;
    writeln!(out)?;
    writeln!(
        out,
        "Run `memoryd sync` to read your sessions. memoryd keeps its copy of a session\n\
         even after the tool deletes it (Claude Code does so after 30 days);\n\
         `memoryd forget` removes it."
    )?;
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
    writeln!(out, "tools     {enabled} enabled")?;
    if !database.exists() {
        writeln!(
            out,
            "database  {} (not created; run `memoryd init`)",
            database.display()
        )?;
        return Ok(());
    }
    // Read-only from here: shared lock if one exists, no migration, no writes.
    let _lock = match database.parent() {
        Some(dir) => lock::acquire_shared_if_present(dir, Duration::from_secs(5))?,
        None => None,
    };
    let mut store = match Store::open_readonly(&database) {
        Ok(store) => store,
        Err(e) => {
            writeln!(
                out,
                "database  {} (recovery-required; run `memoryd sync`)",
                database.display()
            )?;
            return Err(e).context("opening the database read-only");
        }
    };
    let version = store.schema_version()?;
    let n = store.counts()?;
    writeln!(out, "database  {} (schema v{version})", database.display())?;
    writeln!(
        out,
        "sessions  {} ({} of them subagents), {} messages",
        n.sessions, n.subagents, n.messages
    )?;
    writeln!(out, "projects  {}", n.projects)?;
    let synced = store
        .state("last_sync_at")?
        .and_then(|millis| millis.parse::<i64>().ok())
        .map(time::date_time);
    writeln!(out, "synced    {}", synced.as_deref().unwrap_or("never"))?;
    let redacted = store.redaction_totals()?;
    let total: u64 = redacted.iter().map(|(_, hits)| hits).sum();
    if total > 0 {
        let parts: Vec<String> = redacted
            .iter()
            .map(|(name, hits)| format!("{name} {hits}"))
            .collect();
        writeln!(out, "redacted  {total} lifetime ({})", parts.join(", "))?;
    }
    if store.purge_pending()? {
        writeln!(
            out,
            "purge     pending; run `memoryd sync` to remove deleted text from disk"
        )?;
    }
    // Every assembled line below gets the final scan (L3), whatever the
    // schema version: stored diagnostics may predate the current rules.
    let scanner = Redactor::new(&config.privacy.redact_patterns)?;
    if version >= 3 {
        let epoch = policy_epoch(scanner.version(), config.privacy.store_tool_output);
        let withheld = store.withheld(&epoch)?;
        show_withheld(
            out,
            &withheld,
            "not visible; run `memoryd sync`",
            Some(&scanner),
        )?;
    }
    let problems = store.problems()?;
    if !problems.is_empty() {
        writeln!(out, "problems  {}", problems.len())?;
        for (path, error) in problems {
            let line = format!("    {path}: {error}");
            writeln!(out, "{}", scanner.final_scan(&line).as_str())?;
        }
    }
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

/// Takes the writer's lock and opens the database.
fn open_to_write(database: &Path) -> Result<(Lock, Store)> {
    let data_dir = database.parent().context("the database has no folder")?;
    let lock = lock::acquire(data_dir)?;
    Ok((lock, Store::open(database)?))
}

fn run_sync(out: &mut impl Write, config_file: &Path, registry_file: &Path) -> Result<()> {
    let config = Config::load(config_file)?;
    let registry = Registry::load(registry_file)?;
    let (lock, mut store) = open_to_write(&config.database_path(&process_env)?)?;
    let report = sync::run(&lock, &mut store, &config, &registry, &process_env)?;

    writeln!(
        out,
        "loaded    {} ({}), {} unchanged",
        plural(report.loaded, "session"),
        plural(report.messages, "message"),
        report.unchanged
    )?;
    if report.excluded + report.forgotten > 0 {
        writeln!(
            out,
            "skipped   {} excluded, {} forgotten",
            report.excluded, report.forgotten
        )?;
    }
    if report.withheld > 0 {
        writeln!(
            out,
            "withheld  {} (damaged or incomplete sources; prior copies kept, see `memoryd status`)",
            plural(report.withheld, "session")
        )?;
    }
    if report.failed > 0 || report.skipped_records > 0 {
        writeln!(
            out,
            "problems  {} failed, {} unreadable records; see `memoryd status`",
            report.failed, report.skipped_records
        )?;
    }
    if report.redacted > 0 {
        writeln!(out, "redacted  {} again, under new rules", report.redacted)?;
    }
    if !report.unread.is_empty() {
        writeln!(out, "not yet   {}", report.unread.join(", "))?;
    }
    if report.stored_excluded > 0 {
        writeln!(
            out,
            "note      {} from excluded projects still stored; `memoryd forget --dir <DIR>` \
             removes them",
            plural(report.stored_excluded, "session")
        )?;
    }
    if let Some(reason) = &report.stopped {
        writeln!(
            out,
            "stopped   {reason}; what loaded is kept, the rest loads on the next sync"
        )?;
    }
    if report.purge_pending {
        writeln!(
            out,
            "purge     pending; deleted text is still in the store files. Close the \
             readers and run `memoryd sync` to finish; `memoryd status` shows it until then"
        )?;
    }
    Ok(())
}

/// `memoryd search`: read-only, and withheld sessions are reported with
/// their reasons instead of being silently omitted (C17).
/// `memoryd serve`: the read-only MCP tools over stdio (C18). Configuration
/// errors fail before the loop; per-request errors stay inside it.
fn serve(config_file: &Path, registry_file: &Path) -> Result<()> {
    let config = Config::load(config_file)?;
    let database = config.database_path(&process_env)?;
    let redactor = Redactor::new(&config.privacy.redact_patterns)?;
    let epoch = policy_epoch(redactor.version(), config.privacy.store_tool_output);
    mcp::serve_with_registry(&database, &epoch, &redactor, Registry::load(registry_file)?)
}

fn run_web(config_file: &Path, registry_file: &Path, args: &WebArgs) -> Result<()> {
    let config = Config::load(config_file)?;
    let registry = Registry::load(registry_file)?;
    let database = config.database_path(&process_env)?;
    let redactor = Redactor::new(&config.privacy.redact_patterns)?;
    let epoch = policy_epoch(redactor.version(), config.privacy.store_tool_output);
    web::serve(
        &database,
        &epoch,
        config.privacy.store_tool_output,
        redactor,
        registry,
        args.port,
    )
}

fn search(out: &mut impl Write, config_file: &Path, args: &SearchArgs) -> Result<()> {
    let config = Config::load(config_file)?;
    let database = config.database_path(&process_env)?;
    if !database.exists() {
        writeln!(out, "nothing is stored yet; run `memoryd sync` first")?;
        return Ok(());
    }
    let _lock = lock::acquire_shared_if_present(
        database.parent().context("the database has no folder")?,
        Duration::from_secs(5),
    )?;
    let mut store = Store::open_readonly(&database)?;
    let version = store.schema_version()?;
    ensure!(
        version >= 3,
        "database schema v{version}; run `memoryd sync` to migrate it"
    );
    let redactor = Redactor::new(&config.privacy.redact_patterns)?;
    let epoch = policy_epoch(redactor.version(), config.privacy.store_tool_output);
    let query = args.query.join(" ");
    let options = SearchOptions {
        include_undone: args.include_undone,
        include_tools: args.include_tools,
        include_system: args.include_system,
    };
    let (hits, _total) = store.search(&epoch, &query, args.limit.clamp(1, 100), options)?;
    if hits.is_empty() {
        writeln!(
            out,
            "no matches for {}",
            redactor.final_scan(&query).as_str()
        )?;
    }
    for hit in &hits {
        let when = hit.created_at.map(time::date).unwrap_or_default();
        // Final scan of the whole assembled line (L3): the excerpt came
        // from a stored row older rules may have left a secret in, and the
        // tool and session id are stored text too.
        let line = format!(
            "{}:{}  {when}  {}  {}",
            hit.tool, hit.external_id, hit.role, hit.excerpt
        );
        writeln!(out, "{}", redactor.final_scan(&line).as_str())?;
    }
    let withheld = store.withheld(&epoch)?;
    show_withheld(
        out,
        &withheld,
        "not shown; run `memoryd sync`",
        Some(&redactor),
    )?;
    Ok(())
}

/// Withheld sessions and why (C17), shared by `status` and `search`.
fn show_withheld(
    out: &mut impl Write,
    withheld: &[db::WithheldSession],
    note: &str,
    scanner: Option<&Redactor>,
) -> Result<()> {
    if withheld.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "withheld  {} ({note}):",
        plural(withheld.len(), "session")
    )?;
    for session in withheld {
        let locator = session
            .locator
            .as_deref()
            .map_or_else(String::new, |locator| format!(" ({locator})"));
        // The whole assembled line is scanned — locator and ids included,
        // not just the reason (L3).
        let line = format!(
            "    {}:{} [{}] {}{locator}",
            session.tool, session.external_id, session.category, session.reason
        );
        let line = scanner.map_or_else(
            || line.clone(),
            |r| r.final_scan(&line).as_str().to_string(),
        );
        writeln!(out, "{line}")?;
    }
    Ok(())
}

fn forget(out: &mut impl Write, config_file: &Path, args: &Forget) -> Result<()> {
    let config = Config::load(config_file)?;
    // Lines shown to the user are final-scanned whole (L3): titles and
    // project paths in stored rows may predate the current rules.
    let redactor = Redactor::new(&config.privacy.redact_patterns)?;
    let database = config.database_path(&process_env)?;
    ensure!(database.exists(), "nothing is stored yet");
    if args.dir.is_none() && args.sessions.is_empty() {
        // Only looking: shared lock if present, read-only store, no migration.
        let _lock = lock::acquire_shared_if_present(
            database.parent().context("the database has no folder")?,
            Duration::from_secs(5),
        )?;
        let store = Store::open_readonly(&database)?;
        return list_recent(out, &store.sessions()?, &redactor);
    }
    // Preview phase (C13): resolve the exact sessions (and any fork copies)
    // under a shared lock, print them, then let that lock go before asking
    // anything. The questions are asked with no lock held at all, and the
    // preview is bound to the store generation, store id and policy epoch
    // captured with it; the locked phase below rechecks all three.
    let (keys, preview_copies, delete_copies, preview_generation, preview_store, preview_epoch) = {
        let (chosen_keys, copies_keys, generation, store_id, epoch) = {
            let _lock = lock::acquire_shared_if_present(
                database.parent().context("the database has no folder")?,
                Duration::from_secs(5),
            )?;
            let store = Store::open_readonly(&database)?;
            let all = store.sessions()?;

            let chosen = match &args.dir {
                Some(dir) => {
                    let found = in_dir(&all, dir)?;
                    ensure!(
                        !found.is_empty(),
                        "no stored session was run in {}",
                        dir.display()
                    );
                    found
                }
                None => pick(&all, &args.sessions)?,
            };
            let chosen = db::with_subagents(&all, &chosen);
            writeln!(out, "Sessions to delete:")?;
            show(out, &all, &chosen, &redactor)?;

            // Forks and resumed sessions copy messages; follow the copies.
            let mut copies: Vec<i64> = Vec::new();
            loop {
                let holding = [chosen.as_slice(), &copies].concat();
                let more: Vec<i64> = db::with_subagents(&all, &store.sharing(&holding)?)
                    .into_iter()
                    .filter(|row| !holding.contains(row))
                    .collect();
                if more.is_empty() {
                    break;
                }
                copies.extend(more);
            }
            if !copies.is_empty() {
                writeln!(
                    out,
                    "These hold copies of their messages (forks or resumes):"
                )?;
                show(out, &all, &copies, &redactor)?;
            }
            let keys_of = |rows: &[i64]| {
                all.iter()
                    .filter(|session| rows.contains(&session.row))
                    .map(|session| (session.tool.clone(), session.external_id.clone()))
                    .collect::<Vec<_>>()
            };
            (
                keys_of(&chosen),
                keys_of(&copies),
                store.generation()?,
                store.store_id()?,
                store.state("policy_epoch")?,
            )
        };
        let preview_copies = copies_keys.len();
        let delete_copies = !copies_keys.is_empty()
            && (args.copies || (!args.yes && confirm(out, "Delete those too?")?));
        let mut keys = chosen_keys;
        ensure!(!keys.is_empty(), "nothing to delete");
        if delete_copies {
            keys.extend(copies_keys);
        }
        let question = format!(
            "Delete {}? This can't be undone.",
            plural(keys.len(), "session")
        );
        if !args.yes && !confirm(out, &question)? {
            writeln!(out, "Nothing was deleted.")?;
            return Ok(());
        }
        (
            keys,
            preview_copies,
            delete_copies,
            generation,
            store_id,
            epoch,
        )
    };

    // Locked phase: recheck everything the preview was bound to, then delete
    // exactly the previewed sessions. Any change since the preview means a
    // different deletion than the one that was shown and approved.
    let (_lock, mut store) = open_to_write(&database)?;
    let changed =
        "the store changed since the preview; nothing was deleted (run `memoryd forget` again)";
    if let Some(generation) = preview_generation {
        ensure!(store.generation()? == Some(generation), "{changed}");
    }
    if let Some(store_id) = &preview_store {
        ensure!(
            store.store_id()?.as_deref() == Some(store_id.as_str()),
            "{changed}"
        );
    }
    if let Some(epoch) = &preview_epoch {
        ensure!(
            store.state("policy_epoch")?.as_deref() == Some(epoch.as_str()),
            "{changed}"
        );
    }
    let all = store.sessions()?;
    let mut targets = Vec::with_capacity(keys.len());
    for (tool, external_id) in &keys {
        let Some(session) = all
            .iter()
            .find(|session| &session.tool == tool && &session.external_id == external_id)
        else {
            bail!("{changed}");
        };
        targets.push(session.row);
    }
    let done = store.forget(&targets)?;
    writeln!(
        out,
        "Deleted {} ({}). A later sync won't bring them back, and the tools' own files\n\
         are not touched.",
        plural(done.sessions, "session"),
        plural(done.messages, "message")
    )?;
    if done.purge_pending {
        writeln!(
            out,
            "purge     pending; the sessions are deleted, but a running reader keeps \
             its snapshot, so their text may still be in the store files until it \
             closes. Run `memoryd sync` to finish; `memoryd status` shows it until then"
        )?;
    }
    if preview_copies > 0 && !delete_copies {
        writeln!(
            out,
            "Copies of some messages remain in {}; `--copies` would delete them.",
            plural(preview_copies, "other session")
        )?;
    }
    Ok(())
}

fn list_recent(out: &mut impl Write, all: &[SessionInfo], redactor: &Redactor) -> Result<()> {
    for session in all
        .iter()
        .filter(|s| s.parent_external_id.is_none())
        .take(20)
    {
        writeln!(out, "{}", redactor.final_scan(&describe(session)).as_str())?;
    }
    if all.is_empty() {
        writeln!(out, "Nothing is stored yet.")?;
    } else {
        writeln!(out, "\nDelete with `memoryd forget <ID>` or `--dir <DIR>`.")?;
    }
    Ok(())
}

/// Sessions run in `dir` or below it.
fn in_dir(all: &[SessionInfo], dir: &Path) -> Result<Vec<i64>> {
    let dir = std::path::absolute(dir)?;
    let real = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
    Ok(all
        .iter()
        .filter(|session| {
            [&session.cwd, &session.project]
                .into_iter()
                .flatten()
                .map(Path::new)
                .any(|path| path.starts_with(&dir) || path.starts_with(&real))
        })
        .map(|session| session.row)
        .collect())
}

/// The sessions named by `queries`: ids or their starts, optionally `tool:id`.
fn pick(all: &[SessionInfo], queries: &[String]) -> Result<Vec<i64>> {
    queries
        .iter()
        .map(|query| {
            let (tool, id) = match query.split_once(':') {
                Some((tool, id)) if all.iter().any(|s| s.tool == tool) => (Some(tool), id),
                _ => (None, query.as_str()),
            };
            // An unset variable in a script must not match everything.
            ensure!(!id.is_empty(), "a session id can't be empty");
            let matches: Vec<&SessionInfo> = all
                .iter()
                .filter(|s| tool.is_none_or(|t| s.tool == t) && s.external_id.starts_with(id))
                .collect();
            let exact: Vec<&SessionInfo> = matches
                .iter()
                .copied()
                .filter(|s| s.external_id == id)
                .collect();
            // A session's subagents share the start of its id.
            let roots: Vec<&SessionInfo> = matches
                .iter()
                .copied()
                .filter(|s| !s.external_id.contains('/'))
                .collect();
            match (exact.as_slice(), roots.as_slice(), matches.as_slice()) {
                ([one], _, _) | ([], [one], _) | ([], [], [one]) => Ok(one.row),
                (_, _, []) => bail!("no stored session starts with {query:?}"),
                _ => bail!(
                    "{query:?} matches {} sessions; type more of the id",
                    matches.len()
                ),
            }
        })
        .collect()
}

fn show(
    out: &mut impl Write,
    all: &[SessionInfo],
    rows: &[i64],
    redactor: &Redactor,
) -> Result<()> {
    for session in all.iter().filter(|s| rows.contains(&s.row)) {
        writeln!(
            out,
            "  {}",
            redactor.final_scan(&describe(session)).as_str()
        )?;
    }
    Ok(())
}

fn describe(session: &SessionInfo) -> String {
    format!(
        "{}:{}  {}  {}  title: {} ({})",
        session.tool,
        session.external_id,
        session.started_at.map_or_else(|| "?".into(), time::date),
        session
            .project
            .as_deref()
            .or(session.cwd.as_deref())
            .unwrap_or("-"),
        session.title.as_deref().unwrap_or("(untitled)"),
        plural(session.messages, "message")
    )
}

fn plural<N: Display + PartialEq + From<u8>>(n: N, noun: &str) -> String {
    let s = if n == N::from(1) { "" } else { "s" };
    format!("{n} {noun}{s}")
}

/// Asks on stdin; anything but yes means no.
fn confirm(out: &mut impl Write, question: &str) -> Result<bool> {
    write!(out, "{question} [y/N] ")?;
    out.flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    if !answer.ends_with('\n') {
        writeln!(out)?;
    }
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}
