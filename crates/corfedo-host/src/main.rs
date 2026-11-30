//! Single engine executable. The subcommand selects the process role; each role
//! reads its configuration from `CORFEDO_*` environment variables and runs until signalled.
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use corfedo_runtime::{IndexerConfig, SearchConfig, config::process_variables};
use corfedo_telemetry::EngineRole;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "corfedo-engine", version, about, propagate_version = true)]
struct Cli {
    /// Tracing filter directive.
    #[arg(
        long,
        env = corfedo_telemetry::FILTER_ENV,
        global = true,
        default_value = DEFAULT_FILTER,
        value_name = "FILTER"
    )]
    log: String,
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Subcommand, Clone, Copy)]
enum Mode {
    /// Serve search and content for platform-assigned artifacts. Configured by CORFEDO_* environment variables.
    Search,
    /// Claim platform build attempts and publish immutable index artifacts. Configured by CORFEDO_* environment
    /// variables.
    Indexer,
    /// Report the readiness of the role process that runs with the same CORFEDO_DATA_DIR; exits with status 1
    /// when it is not ready. Usable as a container health check.
    Ready {
        /// Also require that the search node's first loads since its start have ended and Control knows it.
        #[arg(long)]
        loaded: bool,
    },
}

const DEFAULT_FILTER: &str = "info";
const UNREADABLE: &str = "reading the configuration from the environment";
const INVALID: &str = "invalid configuration in the environment";

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.mode {
        Mode::Search => {
            let config =
                SearchConfig::from_environment(process_variables()?).context(UNREADABLE)?;
            config.validate().context(INVALID)?;
            let _telemetry = telemetry(EngineRole::Search, &cli.log)?;
            fix_mmap_threshold();
            corfedo_host::search::process::run(config, shutdown()?).await
        }
        Mode::Indexer => {
            let config =
                IndexerConfig::from_environment(process_variables()?).context(UNREADABLE)?;
            config.validate().context(INVALID)?;
            let _telemetry = telemetry(EngineRole::Indexer, &cli.log)?;
            corfedo_host::indexer::process::run(config, shutdown()?).await
        }
        Mode::Ready { loaded } => {
            let data_dir = corfedo_runtime::config::data_dir(process_variables()?)?;
            let report = corfedo_runtime::readiness::read(&data_dir)?;
            println!("{}", serde_json::to_string(&report)?);
            if !report.passes(loaded) {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

/// Serves allocations of 128 KiB and more from their own mappings, so large buffers freed after
/// a load return to the system: glibc's dynamic threshold otherwise keeps them on the heap.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn fix_mmap_threshold() {
    // SAFETY: mallopt only changes allocator parameters and is thread-safe.
    if unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024) } != 1 {
        tracing::warn!(name: "corfedo_mmap_threshold_failed", "the allocator kept its dynamic mmap threshold");
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn fix_mmap_threshold() {}

/// Installs process-global tracing; the returned provider must outlive the role. An empty filter, which an empty
/// `CORFEDO_LOG` gives, is the default filter.
fn telemetry(role: EngineRole, filter: &str) -> Result<impl Sized> {
    let filter = if filter.is_empty() {
        DEFAULT_FILTER
    } else {
        filter
    };
    corfedo_telemetry::install(role, filter).map_err(|e| anyhow::anyhow!("{e}"))
}

/// Cancels the returned token on SIGINT or SIGTERM. Container runtimes stop
/// processes with SIGTERM, so both start the role's configured shutdown grace.
fn shutdown() -> Result<CancellationToken> {
    let stop = CancellationToken::new();
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let signal = stop.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        signal.cancel();
    });
    Ok(stop)
}
