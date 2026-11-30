use corfedo_runtime::{
    certificates::{Checker, LOG_INTERVAL, Watched, check},
    readiness::Readiness,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tracing_subscriber::layer::SubscriberExt;

/// A self-signed certificate for `CN=<name>` with the given `openssl req` validity arguments.
fn certificate(dir: &Path, name: &str, validity: &[&str]) -> PathBuf {
    let path = dir.join(format!("{name}.crt"));
    let output = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
        ])
        .args(["-subj", &format!("/CN={name}")])
        .args(validity)
        .arg("-keyout")
        .arg(dir.join(format!("{name}.key")))
        .arg("-out")
        .arg(&path)
        .output()
        .expect("the openssl command is required for test certificates");
    assert!(
        output.status.success(),
        "openssl: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    path
}

const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(86_400);

/// 2030-01-01T00:00:00Z, the `not_before` of the certificates of [`issued_in_2030`].
fn issued() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_893_456_000)
}

/// A self-signed certificate for `CN=<name>` valid from [`issued`] until `not_after`.
fn issued_in_2030(dir: &Path, name: &str, not_after: &str) -> PathBuf {
    certificate(
        dir,
        name,
        &["-not_before", "20300101000000Z", "-not_after", not_after],
    )
}

fn bundle(dir: &Path, name: &str, parts: &[&Path]) -> PathBuf {
    let path = dir.join(name);
    let pem: Vec<u8> = parts
        .iter()
        .flat_map(|p| std::fs::read(p).unwrap())
        .collect();
    std::fs::write(&path, pem).unwrap();
    path
}

type Event = (tracing::Level, BTreeMap<String, String>);

#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<Event>>>);
struct Fields<'a>(&'a mut BTreeMap<String, String>);
impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().into(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.0.insert(field.name().into(), value.to_string());
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().name() != "certificate_expiry" {
            return;
        }
        let mut fields = BTreeMap::new();
        event.record(&mut Fields(&mut fields));
        self.0
            .lock()
            .unwrap()
            .push((*event.metadata().level(), fields));
    }
}

fn checked(
    files: &[Watched],
) -> (
    Vec<corfedo_runtime::readiness::CertificateProblem>,
    Vec<Event>,
) {
    checked_at(files, SystemTime::now())
}

fn checked_at(
    files: &[Watched],
    now: SystemTime,
) -> (
    Vec<corfedo_runtime::readiness::CertificateProblem>,
    Vec<Event>,
) {
    let events = Events::default();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_subscriber::filter::LevelFilter::DEBUG)
        .with(events.clone());
    let problems = tracing::subscriber::with_default(subscriber, || check("search", files, now));
    let events = events.0.lock().unwrap().clone();
    (problems, events)
}

#[test]
fn expired_and_not_yet_valid_certificates_fail_readiness_and_near_expiry_warns() {
    let dir = tempfile::tempdir().unwrap();
    let served = issued_in_2030(dir.path(), "served", "20310101000000Z");
    let near = issued_in_2030(dir.path(), "near", "20300611000000Z");
    let expired = certificate(
        dir.path(),
        "expired",
        &[
            "-not_before",
            "20200101000000Z",
            "-not_after",
            "20210101000000Z",
        ],
    );
    let future = certificate(
        dir.path(),
        "future",
        &[
            "-not_before",
            "20990101000000Z",
            "-not_after",
            "21000101000000Z",
        ],
    );
    let trust = bundle(dir.path(), "trust.crt", &[&near, &expired, &future]);
    // 2030-06-01T00:00:00Z, ten days before `near` expires.
    let now = issued() + 151 * DAY;
    let (problems, events) = checked_at(
        &[
            Watched {
                usage: "served",
                path: served.clone(),
            },
            Watched {
                usage: "trusted",
                path: trust.clone(),
            },
        ],
        now,
    );

    let summary: Vec<_> = problems
        .iter()
        .map(|p| (p.usage.as_str(), p.subject.as_str(), p.problem.as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            ("trusted", "CN=expired", "expired"),
            ("trusted", "CN=future", "not_yet_valid")
        ]
    );
    assert_eq!(problems[0].path, trust.display().to_string());
    assert!(problems[0].days_remaining.unwrap() < -365);
    assert_eq!(
        problems[0].not_after.as_deref(),
        Some("2021-01-01T00:00:00Z")
    );

    let by_subject = |subject: &str| {
        events
            .iter()
            .find(|(_, f)| f.get("subject").map(String::as_str) == Some(subject))
            .unwrap()
    };
    let (level, fields) = by_subject("CN=near");
    assert_eq!(*level, tracing::Level::WARN);
    assert_eq!(fields["days_remaining"], "10");
    for key in [
        "role",
        "usage",
        "path",
        "subject",
        "not_after",
        "days_remaining",
        "state",
    ] {
        assert!(fields.contains_key(key), "missing {key} in {fields:?}");
    }
    assert_eq!(fields["role"], "search");
    assert_eq!(fields["state"], "expires_soon");
    assert_eq!(by_subject("CN=expired").0, tracing::Level::ERROR);
    assert_eq!(by_subject("CN=future").0, tracing::Level::ERROR);
    assert_eq!(by_subject("CN=served").0, tracing::Level::DEBUG);
}

#[test]
fn a_certificate_expires_soon_within_a_fifth_of_its_lifetime_and_at_most_thirty_days() {
    let dir = tempfile::tempdir().unwrap();
    let second = Duration::from_secs(1);
    for (name, not_after, lifetime, window) in [
        ("year", "20310101000000Z", 365 * DAY, 30 * DAY),
        ("quarter", "20300401000000Z", 90 * DAY, 18 * DAY),
        ("day", "20300102000000Z", DAY, 4 * HOUR + 48 * 60 * second),
    ] {
        let files = [Watched {
            usage: "served",
            path: issued_in_2030(dir.path(), name, not_after),
        }];
        let at = |remaining: Duration| {
            let (problems, events) = checked_at(&files, issued() + lifetime - remaining);
            assert_eq!((problems.len(), events.len()), (0, 1), "{name}");
            let (level, fields) = &events[0];
            (
                fields["state"].clone(),
                *level,
                fields["days_remaining"].clone(),
            )
        };
        let days = |remaining: Duration| (remaining.as_secs() / 86_400).to_string();
        assert_eq!(
            at(lifetime),
            ("valid".into(), tracing::Level::DEBUG, days(lifetime)),
            "{name} at issue"
        );
        assert_eq!(
            at(window),
            ("valid".into(), tracing::Level::DEBUG, days(window)),
            "{name} at the start of its warning window"
        );
        assert_eq!(
            at(window - second),
            (
                "expires_soon".into(),
                tracing::Level::WARN,
                days(window - second)
            ),
            "{name} inside its warning window"
        );
        assert_eq!(
            at(Duration::ZERO),
            ("expires_soon".into(), tracing::Level::WARN, "0".into()),
            "{name} at expiry"
        );
    }
}

#[test]
fn a_one_day_certificate_is_valid_when_an_issuer_renewing_at_two_thirds_has_replaced_it() {
    let dir = tempfile::tempdir().unwrap();
    let files = [Watched {
        usage: "served",
        path: issued_in_2030(dir.path(), "day", "20300102000000Z"),
    }];
    let (problems, events) = checked_at(&files, issued() + 16 * HOUR);
    assert!(problems.is_empty());
    let (level, fields) = &events[0];
    assert_eq!(*level, tracing::Level::DEBUG);
    assert_eq!(fields["state"], "valid");
    assert_eq!(fields["days_remaining"], "0");
}

#[test]
fn unreadable_certificate_files_fail_readiness() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.crt");
    std::fs::write(&empty, "").unwrap();
    let (problems, events) = checked(&[
        Watched {
            usage: "trusted",
            path: dir.path().join("missing.crt"),
        },
        Watched {
            usage: "trusted",
            path: empty,
        },
    ]);
    assert_eq!(problems.len(), 2);
    assert!(problems.iter().all(|p| p.problem == "unreadable"));
    assert!(
        events
            .iter()
            .all(|(level, _)| *level == tracing::Level::ERROR)
    );
}

#[test]
fn a_checker_logs_when_a_state_changes_and_otherwise_hourly() {
    let dir = tempfile::tempdir().unwrap();
    let served = certificate(dir.path(), "short", &["-days", "1"]);
    let mut checker = Checker::new(
        "search",
        vec![Watched {
            usage: "served",
            path: served.clone(),
        }],
    );
    let events = Events::default();
    let dispatch = tracing::Dispatch::new(
        tracing_subscriber::registry()
            .with(tracing_subscriber::filter::LevelFilter::DEBUG)
            .with(events.clone()),
    );
    // One hour before the certificate expires, inside its warning window.
    let start = SystemTime::now() + 23 * HOUR;
    let minute = Duration::from_secs(60);
    let logged = |checker: &mut Checker, at: SystemTime| {
        let before = events.0.lock().unwrap().len();
        let problems = tracing::dispatcher::with_default(&dispatch, || checker.check(at));
        let states: Vec<_> = events.0.lock().unwrap()[before..]
            .iter()
            .map(|(_, f)| f["state"].clone())
            .collect();
        (states, problems.len())
    };
    assert_eq!(
        logged(&mut checker, start),
        (vec!["expires_soon".into()], 0)
    );
    assert_eq!(
        logged(&mut checker, start + minute),
        (vec![], 0),
        "unchanged"
    );
    let expired = start + Duration::from_secs(2 * 86_400);
    assert_eq!(
        logged(&mut checker, expired),
        (vec!["expired".into()], 1),
        "expiry is a change"
    );
    assert_eq!(logged(&mut checker, expired + minute), (vec![], 1));
    assert_eq!(
        logged(&mut checker, expired + LOG_INTERVAL),
        (vec!["expired".into()], 1),
        "hourly"
    );
    assert_eq!(
        logged(&mut checker, expired + LOG_INTERVAL - minute),
        (vec!["expired".into()], 1),
        "the clock went back"
    );
    certificate(dir.path(), "short", &["-days", "365"]);
    assert_eq!(
        logged(&mut checker, expired + LOG_INTERVAL),
        (vec!["valid".into()], 0),
        "a replaced certificate is a change"
    );
}

/// What `ready` reports for the process whose runtime directory is `data_dir`.
fn ready(data_dir: &Path) -> (i32, serde_json::Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_corfedo-engine"))
        .arg("ready")
        .env("CORFEDO_DATA_DIR", data_dir)
        .output()
        .unwrap();
    let report = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.code().unwrap(), report)
}

#[test]
fn the_ready_command_reports_registration_and_names_failing_certificates() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("node");
    std::fs::create_dir_all(&data).unwrap();
    let readiness = Readiness::open(&data);
    assert_eq!(ready(&data).0, 1, "a starting process is not ready");

    readiness.set_registered(true);
    let (status, report) = ready(&data);
    assert_eq!((status, report["ready"].as_bool()), (0, Some(true)));

    let expired = certificate(
        dir.path(),
        "expired",
        &[
            "-not_before",
            "20200101000000Z",
            "-not_after",
            "20210101000000Z",
        ],
    );
    let watched = [Watched {
        usage: "trusted",
        path: expired.clone(),
    }];
    readiness.set_certificates(check("indexer", &watched, SystemTime::now()));
    let (status, report) = ready(&data);
    assert_eq!(status, 1);
    assert_eq!(
        report["certificates"][0]["path"],
        expired.display().to_string()
    );
    assert_eq!(report["certificates"][0]["problem"], "expired");

    readiness.set_certificates(Vec::new());
    readiness.set_registered(false);
    assert_eq!(
        ready(&data).0,
        1,
        "a process without a Control registration is not ready"
    );
}
