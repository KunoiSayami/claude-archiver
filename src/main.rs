mod db;
#[cfg(feature = "upstream")]
mod identity;
mod parser;
#[cfg(feature = "upstream")]
mod push;
mod scanner;
mod stats;
mod types;
#[cfg(feature = "upstream")]
mod upstream;
#[cfg(feature = "web")]
mod web;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::time::Duration;
use tracing::{debug, info, trace, warn};

use db::Db;
use parser::ParsedEvent;
use types::StatsGroup;

#[derive(Parser)]
#[command(
    name = "claude-archiver",
    about = "Archive Claude Code conversations to SQLite"
)]
struct Args {
    /// Path to the SQLite database
    #[arg(long, value_name = "PATH")]
    db: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,

    /// Path to ~/.claude/projects/ (auto-detected if omitted)
    #[arg(long, value_name = "PATH")]
    source: Option<PathBuf>,

    /// Only process this project slug
    #[arg(long, value_name = "SLUG")]
    project: Option<String>,

    /// Also archive subagent session files (<session-uuid>/subagents/*.jsonl)
    #[arg(long)]
    subagents: bool,

    /// Re-process files even if mtime is unchanged
    #[arg(long)]
    force: bool,

    /// Run continuously, polling every N seconds (e.g. --watch 30)
    #[arg(long, value_name = "SECONDS")]
    watch: Option<u64>,

    /// Maximum polling interval when idle, in seconds (default: 1200 = 20 min)
    #[arg(long, value_name = "SECONDS", default_value_t = 1200)]
    max_idle_secs: u64,

    /// Also push new data to this upstream server (base URL, e.g. https://host/archive)
    #[cfg(feature = "upstream")]
    #[arg(long, value_name = "URL")]
    push_url: Option<String>,

    /// File holding the upstream token (or set ARCHIVER_PUSH_TOKEN)
    #[cfg(feature = "upstream")]
    #[arg(long, value_name = "PATH", requires = "push_url")]
    push_token_file: Option<PathBuf>,

    /// Machine name sent to the upstream server (default: this host's name)
    #[cfg(feature = "upstream")]
    #[arg(long, value_name = "NAME", requires = "push_url")]
    origin: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Check whether a file path has been recorded in the database
    Check {
        /// Path to the file to check
        path: PathBuf,
    },
    /// Assign reconstructed message ids to old rows whose source files are gone
    ///
    /// Run `--force` first so rows with a surviving source file get their real id.
    /// Back up the database before running this.
    BackfillMessageIds,
    /// Serve a local web dashboard for token usage (requires the `web` feature)
    #[cfg(feature = "web")]
    Serve {
        /// Address to listen on; keep it on loopback, there is no authentication
        #[arg(long, value_name = "ADDR", default_value = "127.0.0.1:8787")]
        bind: std::net::SocketAddr,
    },
    /// Run the central ingest server that archivers push to (requires the `upstream` feature)
    ///
    /// PostgreSQL is the recommended store: pass --database-url postgres://…
    /// (or set ARCHIVER_UPSTREAM_DATABASE_URL). Without it the SQLite file from
    /// --db is used, which suits a single small installation. Keep each machine's
    /// local SQLite archive as the backup: pushing never changes it. The token
    /// comes from --token-file or ARCHIVER_UPSTREAM_TOKEN (16+ characters).
    #[cfg(feature = "upstream")]
    Upstream {
        /// Address to listen on; plain HTTP, so put a TLS reverse proxy in front
        #[arg(long, value_name = "ADDR", default_value = "127.0.0.1:8788")]
        bind: std::net::SocketAddr,

        /// PostgreSQL connection URL (contains the password: prefer the env var)
        #[arg(
            long,
            value_name = "URL",
            env = "ARCHIVER_UPSTREAM_DATABASE_URL",
            hide_env_values = true
        )]
        database_url: Option<String>,

        /// File holding the shared token pushers must send
        #[arg(long, value_name = "PATH")]
        token_file: Option<PathBuf>,
    },
    /// Print token usage, deduplicated per API response
    Stats {
        /// Group results by this key
        #[arg(long, value_enum, default_value_t = StatsGroup::Model)]
        by: StatsGroup,

        /// Only count responses at or after this date/time (e.g. 2026-11-01)
        #[arg(long, value_name = "DATE")]
        since: Option<String>,

        /// Only count responses before this date/time (exclusive)
        #[arg(long, value_name = "DATE")]
        until: Option<String>,
    },
}

/// A secret from a file (trimmed) or, if no file is given, from `env_var`.
/// Never taken from a plain flag value, which would show up in `ps`.
#[cfg(feature = "upstream")]
fn read_secret(file: Option<&std::path::Path>, env_var: &str) -> Result<String> {
    use anyhow::Context;
    let secret = match file {
        Some(path) => std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?,
        None => std::env::var(env_var)
            .map_err(|_| anyhow::anyhow!("no token: pass a token file or set {env_var}"))?,
    };
    let secret = secret.trim().to_string();
    anyhow::ensure!(!secret.is_empty(), "the token is empty");
    Ok(secret)
}

fn default_db_path() -> Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("cannot determine home dir"))?;
    Ok(home.join("claude-archive.db"))
}

fn default_source_path() -> Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("cannot determine home dir"))?;
    Ok(home.join(".claude").join("projects"))
}

fn default_plans_path() -> Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("cannot determine home dir"))?;
    Ok(home.join(".claude").join("plans"))
}

fn default_global_memory_path() -> Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("cannot determine home dir"))?;
    Ok(home.join(".claude").join("memory"))
}

/// Remembers the session's working directory and, while the project has no
/// repository identity yet (or with `--force`), looks it up with git. The
/// identity is what lets an upstream server recognise the same project on
/// another machine. Results are cached per directory for one run.
#[cfg(feature = "upstream")]
async fn record_identity(
    db: &Db,
    slug: &str,
    session_id: &str,
    events: &[ParsedEvent],
    force: bool,
    cache: &mut std::collections::HashMap<PathBuf, Option<identity::RepoIdentity>>,
) -> Result<()> {
    let Some(cwd) = events.iter().find_map(|e| match e {
        ParsedEvent::Message(row) => row.cwd.as_deref(),
        _ => None,
    }) else {
        return Ok(());
    };
    db.upsert_session(session_id, slug, Some(cwd), None).await?;
    if !force && db.project_has_identity(slug).await? {
        return Ok(());
    }

    let dir = PathBuf::from(cwd);
    let found = match cache.get(&dir) {
        Some(found) => found.clone(),
        None => {
            let probe = dir.clone();
            let found = tokio::task::spawn_blocking(move || identity::detect(&probe)).await?;
            cache.insert(dir, found.clone());
            found
        }
    };
    // A path that has since disappeared must not erase an identity found earlier.
    if let Some(found) = found {
        debug!(%slug, repo_id = %found.repo_id, "identified project");
        db.set_project_identity(slug, &found.repo_id, found.remote.as_deref())
            .await?;
    }
    Ok(())
}

async fn run_once(
    db: &Db,
    source_path: &PathBuf,
    plans_path: &PathBuf,
    global_memory_path: &PathBuf,
    project_filter: Option<&str>,
    include_subagents: bool,
    force: bool,
) -> Result<bool> {
    let projects = scanner::discover_projects(source_path, project_filter)?;
    //info!(count = projects.len(), "discovered projects");

    let mut total_files = 0usize;
    let mut skipped = 0usize;
    let mut messages = 0usize;
    let mut changed = false;
    let mut updated_projects: Vec<&str> = Vec::new();
    #[cfg(feature = "upstream")]
    let mut identity_cache = std::collections::HashMap::new();

    for project in &projects {
        trace!(slug = %project.slug, "processing project");
        db.upsert_project(&project.slug, None).await?;

        let sessions = scanner::discover_sessions(&project.path, include_subagents)?;
        let mut project_changed = false;

        for session in sessions {
            let path_str = session.path.to_string_lossy().to_string();
            total_files += 1;

            if !force && db.is_file_current(&path_str, session.mtime).await? {
                trace!(path = %path_str, "skipping unchanged file");
                skipped += 1;
                continue;
            }

            changed = true;
            project_changed = true;
            trace!(session_id = %session.session_id, slug = %project.slug, "archiving session");

            db.upsert_session(&session.session_id, &project.slug, None, None)
                .await?;

            //tracing::debug!("Read {}", &session.path.display());
            let events = match parser::parse_jsonl(&session.path) {
                Ok(e) => e,
                Err(e) => {
                    warn!(path = %path_str, error = %e, "skipping unreadable file");
                    continue;
                }
            };

            // Derive started_at from the earliest message timestamp
            let started_at = events.iter().find_map(|e| {
                if let ParsedEvent::Message(row) = e {
                    Some(row.timestamp.clone())
                } else {
                    None
                }
            });
            if let Some(ref ts) = started_at {
                db.upsert_session(&session.session_id, &project.slug, None, Some(ts))
                    .await?;
            }

            #[cfg(feature = "upstream")]
            record_identity(
                db,
                &project.slug,
                &session.session_id,
                &events,
                force,
                &mut identity_cache,
            )
            .await?;

            for event in events {
                match event {
                    ParsedEvent::Message(row) => {
                        db.upsert_message(&row).await?;
                        messages += 1;
                    }
                    ParsedEvent::AiTitle { session_id, title } => {
                        trace!(session_id = %session_id, title = %title, "set ai-title");
                        db.update_session_title(&session_id, &title).await?;
                    }
                    ParsedEvent::Raw {
                        session_id,
                        event_type,
                        raw_json,
                    } => {
                        db.insert_raw_event(&session_id, &event_type, &raw_json)
                            .await?;
                    }
                }
            }

            db.mark_file_processed(&path_str, session.mtime).await?;
        }

        if project_changed {
            updated_projects.push(&project.slug);
        }
    }

    let mut plans_archived = 0usize;
    // ── Plan files ────────────────────────────────────────────────────────────
    if plans_path.is_dir() {
        let plans = scanner::discover_plans(plans_path)?;
        for plan in plans {
            if !force && db.is_plan_current(&plan.slug, plan.mtime).await? {
                continue;
            }
            match std::fs::read_to_string(&plan.path) {
                Ok(content) => {
                    db.insert_plan_revision(&plan.slug, &content, plan.mtime)
                        .await?;
                    debug!(slug = %plan.slug, "archived plan");
                    plans_archived += 1;
                    changed = true;
                }
                Err(e) => warn!(slug = %plan.slug, error = %e, "could not read plan file"),
            }
        }
    }

    // ── Memory files ─────────────────────────────────────────────────────────
    let mut memories_archived = 0usize;

    // Global memory: ~/.claude/memory/*.md
    if global_memory_path.is_dir() {
        let entries = scanner::discover_memory_files(global_memory_path, "global")?;
        for mem in entries {
            if !force
                && db
                    .is_memory_current(&mem.scope, &mem.name, mem.mtime)
                    .await?
            {
                continue;
            }
            match std::fs::read_to_string(&mem.path) {
                Ok(content) => {
                    db.insert_memory_revision(&mem.scope, &mem.name, &content, mem.mtime)
                        .await?;
                    trace!(scope = %mem.scope, name = %mem.name, "archived memory");
                    memories_archived += 1;
                    changed = true;
                }
                Err(e) => warn!(name = %mem.name, error = %e, "could not read global memory file"),
            }
        }
    }

    // Per-project memory: ~/.claude/projects/<slug>/memory/*.md
    for project in &projects {
        let mem_dir = project.path.join("memory");
        if !mem_dir.is_dir() {
            continue;
        }
        let entries = scanner::discover_memory_files(&mem_dir, &project.slug)?;
        for mem in entries {
            if !force
                && db
                    .is_memory_current(&mem.scope, &mem.name, mem.mtime)
                    .await?
            {
                continue;
            }
            match std::fs::read_to_string(&mem.path) {
                Ok(content) => {
                    db.insert_memory_revision(&mem.scope, &mem.name, &content, mem.mtime)
                        .await?;
                    trace!(scope = %mem.scope, name = %mem.name, "archived memory");
                    memories_archived += 1;
                    changed = true;
                }
                Err(e) => {
                    warn!(scope = %mem.scope, name = %mem.name, error = %e, "could not read memory file")
                }
            }
        }
    }

    if messages > 0 || plans_archived > 0 || memories_archived > 0 {
        info!(
            total_files,
            skipped,
            messages,
            plans_archived,
            memories_archived,
            projects = ?updated_projects,
            "run complete"
        );
    }

    Ok(changed)
}

#[tokio::main]
async fn main() -> Result<()> {
    let running_under_systemd = std::env::var_os("JOURNAL_STREAM").is_some();

    let subscriber = tracing_subscriber::fmt().with_env_filter(
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
    );

    if running_under_systemd {
        subscriber.without_time().init();
    } else {
        subscriber.init();
    }

    let args = Args::parse();

    let db_path = match args.db {
        Some(ref p) => p.clone(),
        None => default_db_path()?,
    };

    // Runs before the local database is opened: with PostgreSQL selected there
    // must be no side effect of creating or migrating a local SQLite file.
    #[cfg(feature = "upstream")]
    if let Some(Command::Upstream {
        bind,
        ref database_url,
        ref token_file,
    }) = args.command
    {
        let token = read_secret(token_file.as_deref(), "ARCHIVER_UPSTREAM_TOKEN")?;
        let store = upstream::Store::open(database_url.as_deref(), &db_path).await?;
        let shutdown = Shutdown::on_ctrl_c();
        return upstream::serve(store, token, bind, shutdown.subscribe().wait()).await;
    }

    info!(db = %db_path.display(), "claude-archiver starting");

    let db = Db::open(&db_path).await?;

    if let Some(Command::Check { path }) = args.command {
        let path_str = path.to_string_lossy().to_string();
        let known = db.is_file_known(&path_str).await?;
        if known {
            info!(path = %path_str, "file is in database");
        } else {
            info!(path = %path_str, "file is NOT in database");
        }
        db.close().await;
        return Ok(());
    }

    if let Some(Command::BackfillMessageIds) = args.command {
        let updated = db.backfill_message_ids().await?;
        info!(updated, "assigned reconstructed message ids");
        db.close().await;
        return Ok(());
    }

    if let Some(Command::Stats { by, since, until }) = args.command {
        let rows = db
            .token_stats(by, since.as_deref(), until.as_deref())
            .await?;
        let missing = db.count_missing_message_id().await?;
        stats::print_table(&rows);
        if missing > 0 {
            warn!(
                missing,
                "rows have no message_id and are not deduplicated (counted too high); \
                 run with --force to backfill from source files that still exist"
            );
        }
        db.close().await;
        return Ok(());
    }

    let source_path = match args.source {
        Some(ref p) => p.clone(),
        None => default_source_path()?,
    };
    let plans_path = default_plans_path()?;
    let global_memory_path = default_global_memory_path()?;

    info!(source = %source_path.display(), "archiving");

    #[cfg(feature = "upstream")]
    let push_config = match args.push_url {
        Some(ref url) => {
            let token = read_secret(args.push_token_file.as_deref(), "ARCHIVER_PUSH_TOKEN")?;
            let origin = args.origin.clone().unwrap_or_else(push::default_origin);
            info!(%origin, "pushing new data to the upstream server");
            Some(std::sync::Arc::new(push::PushConfig::new(
                url, token, origin,
            )?))
        }
        None => None,
    };

    let watch_config = |base_secs: u64| WatchConfig {
        source_path: source_path.clone(),
        plans_path: plans_path.clone(),
        global_memory_path: global_memory_path.clone(),
        project: args.project.clone(),
        include_subagents: args.subagents,
        force: args.force,
        base_secs,
        max_idle_secs: args.max_idle_secs,
        #[cfg(feature = "upstream")]
        push: push_config.clone(),
    };

    // `serve` runs the dashboard; with `--watch` the archive loop runs beside it.
    #[cfg(feature = "web")]
    if let Some(Command::Serve { bind }) = args.command {
        let shutdown = Shutdown::on_ctrl_c();
        let watcher = args.watch.map(|secs| {
            tokio::spawn(watch_loop(
                db.clone(),
                watch_config(secs),
                shutdown.subscribe(),
            ))
        });

        let result = web::serve(db.clone(), bind, shutdown.subscribe().wait()).await;
        // Also stops the watcher when the server failed (e.g. address in use).
        shutdown.trigger();
        if let Some(watcher) = watcher {
            let _ = watcher.await;
        }
        db.close().await;
        return result;
    }

    match args.watch {
        None => {
            let _ = run_once(
                &db,
                &source_path,
                &plans_path,
                &global_memory_path,
                args.project.as_deref(),
                args.subagents,
                args.force,
            )
            .await?;
            #[cfg(feature = "upstream")]
            if let Some(ref push) = push_config {
                // One-shot: a failed push is an error exit so cron/systemd notice.
                push::push_pending(&db, push).await?;
            }
        }
        Some(interval_secs) => {
            let shutdown = Shutdown::on_ctrl_c();
            watch_loop(
                db.clone(),
                watch_config(interval_secs),
                shutdown.subscribe(),
            )
            .await;
        }
    }
    db.close().await;

    Ok(())
}

/// Process-wide shutdown flag. Unlike awaiting `ctrl_c()` in each place, the flag
/// is sticky, so a Ctrl-C that arrives while an archive run is busy is not lost,
/// and several tasks (watch loop, web server) can observe it.
#[derive(Clone)]
struct Shutdown(std::sync::Arc<tokio::sync::watch::Sender<bool>>);

struct ShutdownSignal(tokio::sync::watch::Receiver<bool>);

impl Shutdown {
    /// Installs the Ctrl-C handler (so call it only in long-running modes).
    fn on_ctrl_c() -> Self {
        let this = Self(std::sync::Arc::new(tokio::sync::watch::channel(false).0));
        let tx = this.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            info!("received Ctrl-C, shutting down");
            tx.trigger();
        });
        this
    }

    fn trigger(&self) {
        self.0.send_replace(true);
    }

    fn subscribe(&self) -> ShutdownSignal {
        ShutdownSignal(self.0.subscribe())
    }
}

impl ShutdownSignal {
    fn is_set(&self) -> bool {
        *self.0.borrow()
    }

    #[cfg(any(feature = "web", feature = "upstream"))]
    async fn wait(mut self) {
        let _ = self.0.wait_for(|set| *set).await;
    }
}

struct WatchConfig {
    source_path: PathBuf,
    plans_path: PathBuf,
    global_memory_path: PathBuf,
    project: Option<String>,
    include_subagents: bool,
    force: bool,
    base_secs: u64,
    max_idle_secs: u64,
    #[cfg(feature = "upstream")]
    push: Option<std::sync::Arc<push::PushConfig>>,
}

/// Pushes pending data upstream if configured. A failure is logged and retried
/// on the next poll; it never stops archiving. Returns whether anything was sent.
#[cfg(feature = "upstream")]
async fn push_if_configured(db: &Db, push: Option<&push::PushConfig>) -> bool {
    let Some(push) = push else { return false };
    match push::push_pending(db, push).await {
        Ok(n) => n > 0,
        Err(e) => {
            warn!(error = %format!("{e:#}"), "push to upstream failed, will retry");
            false
        }
    }
}

/// Poll and archive until `shutdown` is set.
async fn watch_loop(db: Db, config: WatchConfig, mut shutdown: ShutdownSignal) {
    const STEP_DOWN_AFTER: u32 = 5;

    let base_secs = config.base_secs;
    let max_idle = if config.max_idle_secs < base_secs {
        warn!(
            base_secs,
            max_idle_secs = config.max_idle_secs,
            "max-idle-interval less than watch interval, clamping"
        );
        base_secs
    } else {
        config.max_idle_secs
    };
    // Fibonacci back-off state: prev is the interval before current,
    // current is the active sleep duration. After STEP_DOWN_AFTER idle
    // polls the next interval = current + prev, capped at max_idle.
    let mut current_secs = base_secs;
    let mut prev_secs = base_secs;
    let mut idle_streak: u32 = 0;

    info!(
        base_secs,
        max_idle_secs = max_idle,
        "watch mode enabled — press Ctrl-C to stop"
    );

    while !shutdown.is_set() {
        #[allow(unused_mut)]
        let mut changed = match run_once(
            &db,
            &config.source_path,
            &config.plans_path,
            &config.global_memory_path,
            config.project.as_deref(),
            config.include_subagents,
            config.force,
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "run failed, will retry");
                false
            }
        };

        #[cfg(feature = "upstream")]
        if push_if_configured(&db, config.push.as_deref()).await {
            changed = true;
        }

        if changed {
            if current_secs != base_secs {
                trace!(
                    idle_streak,
                    interval = base_secs,
                    "activity detected: resuming fast polling"
                );
            }
            idle_streak = 0;
            current_secs = base_secs;
            prev_secs = base_secs;
        } else {
            idle_streak += 1;
            if idle_streak >= STEP_DOWN_AFTER && current_secs < max_idle {
                let next = current_secs.saturating_add(prev_secs).min(max_idle);
                trace!(
                    idle_streak,
                    old = current_secs,
                    new = next,
                    "idle: slowing poll frequency"
                );
                prev_secs = current_secs;
                current_secs = next;
            }
        }

        trace!(sleep_secs = current_secs, "sleeping until next poll");

        // Sleep until next poll, but wake immediately on shutdown.
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(current_secs)) => {}
            _ = shutdown.0.wait_for(|set| *set) => break,
        }
    }
}
