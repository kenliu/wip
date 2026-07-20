use clap::{Parser, Subcommand};

mod config;
mod fast_mode;
mod index;
mod install_mode;
mod keychain;
mod scan_mode;
mod stats_mode;
mod user_mode;
mod util;

#[derive(Parser)]
#[command(name = "wip")]
#[command(about = "Find and resume your in-progress LLM sessions")]
#[command(version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("GIT_SHA"), ")"))]
#[command(after_help = concat!("Build: ", env!("CARGO_PKG_VERSION"), " (", env!("GIT_SHA"), ")"))]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Run a scan in the background while the TUI is open
    #[arg(long)]
    background_scan: bool,
    /// Filter sessions to a project directory [default: current directory when flag is given]
    #[arg(short, long)]
    project: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Scan filesystem for sessions and summarize their state
    Scan {
        #[arg(long)]
        force: bool,
    },
    /// fzf-powered session picker (requires fzf)
    Fast,
    /// Store an Anthropic API key in the system keychain
    Auth,
    /// Install launchd agent for automatic background scanning (macOS)
    Install,
    /// Uninstall the launchd agent
    Uninstall,
    /// Manage the session index
    Index {
        #[command(subcommand)]
        action: IndexAction,
    },
    /// Show token usage and scan statistics
    Stats,
    /// Flag a session by ID (supports unique prefix matching)
    Flag {
        /// Full or partial session ID
        session_id: String,
    },
    /// Remove the flag from a session by ID (supports unique prefix matching)
    Unflag {
        /// Full or partial session ID
        session_id: String,
    },
    /// Mark a session done by ID, hiding it from views (supports unique prefix matching)
    Done {
        /// Full or partial session ID
        session_id: String,
    },
}

#[derive(Subcommand)]
enum IndexAction {
    /// Delete the index file, forcing a full rescan on next `wip scan`
    Clear,
}

pub fn matches_project(session_cwd: Option<&str>, project_dir: Option<&str>) -> bool {
    match project_dir {
        None => true,
        Some(dir) => match session_cwd {
            Some(cwd) => cwd.starts_with(dir),
            None => false,
        },
    }
}

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();
    let cli = Cli::parse();

    let project_dir = cli.project.map(|p| {
        let path = if p == "." { std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")) } else { std::path::PathBuf::from(&p) };
        std::fs::canonicalize(&path)
            .unwrap_or(path)
            .to_string_lossy()
            .to_string()
    });

    let result = match cli.command {
        None => user_mode::run(cli.background_scan, project_dir.as_deref()).await,
        Some(Command::Fast) => fast_mode::run(project_dir.as_deref()).await,
        Some(Command::Scan { force }) => scan_mode::run(force, false).await,
        Some(Command::Auth) => scan_mode::run_auth().await,
        Some(Command::Install) => install_mode::install(),
        Some(Command::Uninstall) => install_mode::uninstall(),
        Some(Command::Index {
            action: IndexAction::Clear,
        }) => index_clear(),
        Some(Command::Stats) => stats_mode::run(),
        Some(Command::Flag { session_id }) => flag_session(&session_id, true),
        Some(Command::Unflag { session_id }) => flag_session(&session_id, false),
        Some(Command::Done { session_id }) => done_session(&session_id),
    };

    if let Err(e) = result {
        let msg = e.to_string();
        // Setup guides and user-facing messages are self-describing; other errors get a prefix.
        if msg.starts_with("wip ") {
            eprintln!("{}", msg);
        } else {
            eprintln!("Error: {}", msg);
        }
        std::process::exit(1);
    }
}

/// Resolve a prefix to a (session_id, summary) pair. If no indexed session matches
/// and `index_if_missing` is set, fall back to indexing the session from its JSONL
/// file on disk — the session you're acting on is often the one you're *in*, which
/// the scanner hasn't indexed yet (it skips files modified in the last 30s and only
/// runs periodically). The freshly indexed entry has an empty summary; the next scan
/// fills it in.
fn resolve_session(
    idx: &mut index::Index,
    prefix: &str,
    index_if_missing: bool,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    // Clone eagerly so the immutable borrow of `idx` from find_by_prefix is released
    // before we may need to mutate `idx` in the fallback path.
    let found = idx
        .find_by_prefix(prefix)
        .map(|s| (s.session_id.clone(), s.summary.clone()));

    match found {
        Ok(pair) => Ok(pair),
        Err(e) => {
            if index_if_missing {
                Ok((index_session_from_disk(idx, prefix)?, String::new()))
            } else {
                Err(e.into())
            }
        }
    }
}

/// Format a session's summary for CLI output, falling back to a placeholder when the
/// session was just indexed from disk and hasn't been summarized yet.
fn summary_label(summary: &str) -> &str {
    if summary.is_empty() {
        "(awaiting summary on next scan)"
    } else {
        summary
    }
}

fn flag_session(prefix: &str, flagged: bool) -> Result<(), Box<dyn std::error::Error>> {
    let path = index::index_path();
    let _lock = index::acquire_lock()?;
    let mut idx = index::Index::load(&path)?;

    // Index a missing session only when flagging; unflag has nothing useful to create.
    let (session_id, summary) = resolve_session(&mut idx, prefix, flagged)?;

    idx.set_flagged(&session_id, flagged);
    idx.save(&path)?;

    let verb = if flagged { "Flagged" } else { "Unflagged" };
    println!("{} session {} {}", verb, session_id, summary_label(&summary));
    Ok(())
}

fn done_session(prefix: &str) -> Result<(), Box<dyn std::error::Error>> {
    let path = index::index_path();
    let _lock = index::acquire_lock()?;
    let mut idx = index::Index::load(&path)?;

    // Mark done indexes a missing session so the "done" state persists even for the
    // session you're currently in, which the scanner hasn't seen yet.
    let (session_id, summary) = resolve_session(&mut idx, prefix, true)?;

    idx.set_manually_done(&session_id, true);
    idx.save(&path)?;

    println!("Marked session {} done {}", session_id, summary_label(&summary));
    Ok(())
}

/// Build an index entry for a session that hasn't been scanned yet by reading its
/// JSONL file directly. Used by `wip flag` so you can flag the session you're
/// currently in before the scanner has had a chance to summarize it. Returns the
/// resolved session ID. No LLM call is made — `summary`/`left_off` are left empty
/// and `file_modified_at` is set to the real mtime so the next scan re-summarizes it.
fn index_session_from_disk(
    idx: &mut index::Index,
    session_id: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    use index::{SessionEntry, SessionStatus};

    // Session JSONL files live at ~/.claude/projects/<project>/<session-id>.jsonl.
    let home = dirs::home_dir().ok_or("Could not find home directory")?;
    let pattern = home
        .join(".claude/projects/**")
        .join(format!("{session_id}.jsonl"));
    let file = glob::glob(&pattern.to_string_lossy())?
        .filter_map(Result::ok)
        .next()
        .ok_or_else(|| {
            format!("No session found matching '{session_id}': not in index and no JSONL file on disk")
        })?;

    let context = scan_mode::jsonl_parser::parse_and_extract(&file)?;
    let continuation = scan_mode::jsonl_parser::is_continuation_session(&file);

    let meta = std::fs::metadata(&file)?;
    let file_modified_at = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    idx.upsert(SessionEntry {
        path: file.to_string_lossy().to_string(),
        session_id: session_id.to_string(),
        provider: "claude-code".to_string(),
        // Flagging from inside a session means it's live, so it's in progress by definition.
        status: SessionStatus::InProgress,
        file_modified_at,
        last_scanned_at: 0,
        summary: String::new(),
        left_off: String::new(),
        cwd: context.cwd,
        continuation,
        last_prompt: context.last_prompt,
        manually_done: false,
        flagged: false, // the caller sets this via set_flagged
        custom_title: context.custom_title,
        file_size_bytes: meta.len(),
        turn_count: context.turn_count,
        message_count: context.message_count,
        duration_secs: context.duration_secs,
    });

    Ok(session_id.to_string())
}

fn index_clear() -> Result<(), Box<dyn std::error::Error>> {
    let path = index::index_path();
    if path.exists() {
        std::fs::remove_file(&path)?;
        println!("Deleted {}", path.display());
    } else {
        println!(
            "Index does not exist ({}), nothing to clear.",
            path.display()
        );
    }
    Ok(())
}
