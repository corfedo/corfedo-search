//! Certificate expiry checks shared by both roles. A process checks the certificates it serves or presents and the CA
//! certificates it trusts with every identity reload ([`crate::identity::RELOAD_INTERVAL`]); expired, not-yet-valid and
//! unreadable certificates fail readiness. A logged check emits one `certificate_expiry` event per certificate: a
//! warning within the certificate's [`warning_window`] before expiry and an error once a certificate is expired or not
//! yet valid. The platform logs the same event with the same fields. A [`Checker`] logs when a certificate's state
//! changes and otherwise every [`LOG_INTERVAL`].
use crate::readiness::CertificateProblem;
use std::{
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use x509_cert::Certificate;

/// The longest warning window in days, which applies to certificates valid for 150 days or more.
pub const WARNING_DAYS: u64 = 30;
/// The share of a certificate's lifetime that its warning window covers: one fifth.
const WARNING_LIFETIME_DIVISOR: u32 = 5;
/// The longest interval between logged checks while no certificate changes state.
pub const LOG_INTERVAL: Duration = Duration::from_secs(3600);

/// A PEM file whose certificates the process checks, and how it uses them.
#[derive(Clone, Debug)]
pub struct Watched {
    /// `served` for a listener's certificate chain, `trusted` for CA certificates the process trusts.
    pub usage: &'static str,
    pub path: PathBuf,
}

/// The workload certificate, `served` by a role with a listener and `presented` otherwise, and the trust
/// bundle.
pub fn watched(common: &crate::CommonConfig, listener: bool) -> Vec<Watched> {
    vec![
        Watched {
            usage: if listener { "served" } else { "presented" },
            path: common.identity.certificate.clone(),
        },
        Watched {
            usage: "trusted",
            path: common.trust_bundle.clone(),
        },
    ]
}

/// The state of one certificate, or of a file without readable certificates, at one check.
struct Finding {
    usage: &'static str,
    path: String,
    subject: String,
    not_after: Option<String>,
    days_remaining: Option<i64>,
    /// `valid`, `expires_soon`, `expired`, `not_yet_valid` or `unreadable`.
    state: &'static str,
    error: Option<String>,
}

fn evaluate(files: &[Watched], now: SystemTime) -> Vec<Finding> {
    let mut findings = Vec::new();
    for file in files {
        let path = file.path.display().to_string();
        let certificates = std::fs::read(&file.path)
            .map_err(anyhow::Error::from)
            .and_then(|pem| {
                // x509-cert 0.2 panics on input without a PEM block instead of returning an error.
                if !pem.windows(11).any(|w| w == b"-----BEGIN ") {
                    return Ok(Vec::new());
                }
                Certificate::load_pem_chain(&pem).map_err(anyhow::Error::from)
            });
        let certificates = match certificates {
            Ok(certificates) if !certificates.is_empty() => certificates,
            unreadable => {
                findings.push(Finding {
                    usage: file.usage,
                    path,
                    subject: String::new(),
                    not_after: None,
                    days_remaining: None,
                    state: "unreadable",
                    error: Some(
                        unreadable
                            .err()
                            .map_or("the file contains no certificates".into(), |e| {
                                e.to_string()
                            }),
                    ),
                });
                continue;
            }
        };
        for certificate in certificates {
            let tbs = &certificate.tbs_certificate;
            let not_before = tbs.validity.not_before.to_system_time();
            let not_after = tbs.validity.not_after.to_system_time();
            let days_remaining = days_between(now, not_after);
            let state = if now > not_after {
                "expired"
            } else if now < not_before {
                "not_yet_valid"
            } else {
                let lifetime = not_after.duration_since(not_before).unwrap_or_default();
                let remaining = not_after.duration_since(now).unwrap_or_default();
                if remaining < warning_window(lifetime) {
                    "expires_soon"
                } else {
                    "valid"
                }
            };
            findings.push(Finding {
                usage: file.usage,
                path: path.clone(),
                subject: tbs.subject.to_string(),
                not_after: Some(tbs.validity.not_after.to_string()),
                days_remaining: Some(days_remaining),
                state,
                error: None,
            });
        }
    }
    findings
}

fn log(role: &str, findings: &[Finding]) {
    for f in findings {
        let (usage, path, state) = (f.usage, f.path.as_str(), f.state);
        if let Some(error) = &f.error {
            tracing::error!(name: "certificate_expiry", role, usage, path, error, state,
                "certificate file cannot be read");
            continue;
        }
        let (subject, not_after) = (
            f.subject.as_str(),
            f.not_after.as_deref().unwrap_or_default(),
        );
        let days_remaining = f.days_remaining.unwrap_or_default();
        macro_rules! event {
            ($level:ident) => {
                tracing::$level!(name: "certificate_expiry", role, usage, path, subject, not_after,
                    days_remaining, state, "certificate {}", state)
            };
        }
        match state {
            "expired" | "not_yet_valid" => event!(error),
            "expires_soon" => event!(warn),
            _ => event!(debug),
        }
    }
}

fn problems(findings: &[Finding]) -> Vec<CertificateProblem> {
    findings
        .iter()
        .filter(|f| matches!(f.state, "expired" | "not_yet_valid" | "unreadable"))
        .map(|f| CertificateProblem {
            usage: f.usage.into(),
            path: f.path.clone(),
            subject: f.subject.clone(),
            not_after: f.not_after.clone(),
            days_remaining: f.days_remaining,
            problem: f.state.into(),
        })
        .collect()
}

/// Checks every certificate in the watched files at `now`, logs the events and returns the
/// certificates that fail readiness. An unreadable file fails readiness too.
pub fn check(role: &str, files: &[Watched], now: SystemTime) -> Vec<CertificateProblem> {
    let findings = evaluate(files, now);
    log(role, &findings);
    problems(&findings)
}

/// Repeated checks of one process's watched files that log only when a certificate's state, subject or expiry
/// differs from the last logged check, when [`LOG_INTERVAL`] has passed since it, or when the clock went back.
pub struct Checker {
    role: &'static str,
    files: Vec<Watched>,
    /// The state of each certificate at the last logged check, and when it ran.
    logged: Option<(Vec<CertificateState>, SystemTime)>,
}

/// Path, subject, `not_after` and state of one certificate.
type CertificateState = (String, String, Option<String>, &'static str);

impl Checker {
    pub fn new(role: &'static str, files: Vec<Watched>) -> Self {
        Self {
            role,
            files,
            logged: None,
        }
    }

    /// Checks at `now` and returns the certificates that fail readiness.
    pub fn check(&mut self, now: SystemTime) -> Vec<CertificateProblem> {
        let findings = evaluate(&self.files, now);
        let states: Vec<_> = findings
            .iter()
            .map(|f| {
                (
                    f.path.clone(),
                    f.subject.clone(),
                    f.not_after.clone(),
                    f.state,
                )
            })
            .collect();
        let due = self.logged.as_ref().is_none_or(|(last, at)| {
            *last != states
                || !matches!(now.duration_since(*at), Ok(elapsed) if elapsed < LOG_INTERVAL)
        });
        if due {
            log(self.role, &findings);
            self.logged = Some((states, now));
        }
        problems(&findings)
    }
}

/// How long before its expiry a certificate valid for `lifetime` (`not_after` − `not_before`) is `expires_soon`: one
/// fifth of the lifetime, at most [`WARNING_DAYS`]. A one-year certificate warns 30 days ahead, a 90-day certificate
/// 18 days ahead and a 24-hour certificate 4 hours 48 minutes ahead, so a certificate that an automated issuer
/// replaces at two thirds of its lifetime warns only when a renewal did not happen.
pub fn warning_window(lifetime: Duration) -> Duration {
    (lifetime / WARNING_LIFETIME_DIVISOR).min(Duration::from_secs(WARNING_DAYS * 86_400))
}

/// Whole days from `now` to `then`, rounded toward negative infinity so an expired certificate reports
/// a negative count.
pub fn days_between(now: SystemTime, then: SystemTime) -> i64 {
    let seconds = |t: SystemTime| match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    };
    (seconds(then) - seconds(now)).div_euclid(86_400)
}
