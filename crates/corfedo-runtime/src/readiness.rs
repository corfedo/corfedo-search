//! Process readiness, published as `readiness.json` in the runtime directory so that
//! `corfedo-engine ready` (a container health check) can read it from another process.
//!
//! A process is ready while it holds a current Control registration, its workload identity loads and
//! chains to its trust bundle, and no certificate it serves or trusts is expired, not yet valid or
//! unreadable. Readiness never affects liveness.
//!
//! A search node is also loaded once Control accepted a readiness report in which no placement of the
//! first assignment snapshot the node accepted since its start was still loading. A placement that
//! reports loading while every load it waits for has ended counts as not loading, and one that reports
//! the failure of its tenant's first module index while that index is retried counts as loading. Loaded
//! holds for the rest of the process's life, whatever happens to its registration; `corfedo-engine ready
//! --loaded` requires a process that is both ready and loaded.
use crate::durable;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

const FILE: &str = "readiness.json";

/// A certificate that fails readiness.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificateProblem {
    pub usage: String,
    pub path: String,
    pub subject: String,
    pub not_after: Option<String>,
    pub days_remaining: Option<i64>,
    /// `expired`, `not_yet_valid` or `unreadable`.
    pub problem: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub ready: bool,
    pub registered: bool,
    pub certificates: Vec<CertificateProblem>,
    /// Why the workload identity or the trust bundle fails readiness: a refused update, or an identity
    /// that does not chain to the bundle.
    pub identity: Option<String>,
    /// Whether the search node's first loads since its start have ended and Control knows it. Never
    /// true for an indexer.
    pub loaded: bool,
}

impl Report {
    /// Whether the process passes the readiness check, which with `loaded` also requires a loaded
    /// search node.
    pub fn passes(&self, loaded: bool) -> bool {
        self.ready && (self.loaded || !loaded)
    }
}

pub struct Readiness {
    path: PathBuf,
    report: Mutex<Report>,
}

impl Readiness {
    /// Starts not ready; the caller holds the runtime directory's process lock.
    pub fn open(data_dir: &Path) -> Self {
        let readiness = Self {
            path: data_dir.join(FILE),
            report: Mutex::new(Report::default()),
        };
        readiness.publish(&Report::default());
        readiness
    }

    pub fn set_registered(&self, registered: bool) {
        self.update(|r| r.registered = registered);
    }

    pub fn set_certificates(&self, certificates: Vec<CertificateProblem>) {
        self.update(|r| r.certificates = certificates);
    }

    pub fn set_identity(&self, problem: Option<String>) {
        self.update(|r| r.identity = problem);
    }

    /// Records that the node is loaded; it stays loaded.
    pub fn set_loaded(&self) {
        self.update(|r| r.loaded = true);
    }

    pub fn loaded(&self) -> bool {
        self.report.lock().expect("readiness").loaded
    }

    pub fn report(&self) -> Report {
        self.report.lock().expect("readiness").clone()
    }

    fn update(&self, change: impl FnOnce(&mut Report)) {
        let mut report = self.report.lock().expect("readiness");
        let before = report.clone();
        change(&mut report);
        report.ready =
            report.registered && report.certificates.is_empty() && report.identity.is_none();
        if *report != before {
            self.publish(&report);
        }
    }

    fn publish(&self, report: &Report) {
        let written = serde_json::to_vec(report)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| durable::write(&self.path, &bytes));
        if let Err(error) = written {
            tracing::warn!(name: "corfedo_readiness_unwritable", path = %self.path.display(), error = %error,
                "readiness file cannot be written");
        }
    }
}

/// Reads the readiness a process in `data_dir` last published.
pub fn read(data_dir: &Path) -> Result<Report> {
    let path = data_dir.join(FILE);
    let bytes =
        durable::read(&path, 1024 * 1024).with_context(|| format!("reading {}", path.display()))?;
    Ok(serde_json::from_slice(&bytes)?)
}
