//! The process's workload identity, an X.509-SVID `spiffe://<trust domain>/engine/<role>/<node ID>`, and the CA
//! bundle it trusts. Both are read from files and reread every [`RELOAD_INTERVAL`]; the trust bundle and the
//! identity are replaced independently. Whether the identity chains to the bundle and is valid now is a readiness
//! question: a process whose certificate is expired, not yet valid or issued by another CA keeps running, not ready,
//! until its files are replaced.
use crate::{certificates::Checker, readiness::Readiness, tls};
use anyhow::{Context, Result, bail, ensure};
use rustls::{
    RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer, UnixTime, pem::PemObject},
    server::ParsedCertificate,
    sign::CertifiedKey,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, SystemTime},
};
use tokio_util::sync::CancellationToken;
use x509_cert::{
    Certificate,
    der::{Decode, oid::AssociatedOid, oid::ObjectIdentifier},
    ext::pkix::{BasicConstraints, ExtendedKeyUsage, KeyUsage, SubjectAltName, name::GeneralName},
};

/// Interval between rereads of the identity and trust files after startup.
pub const RELOAD_INTERVAL: Duration = Duration::from_secs(60);
const SERVER_AUTH: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.1");
const CLIENT_AUTH: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.2");
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// The engine role a certificate names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineRole {
    Search,
    Indexer,
}

impl EngineRole {
    pub fn segment(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Indexer => "indexer",
        }
    }
}

/// A parsed SPIFFE ID: `spiffe://<trust domain><path>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpiffeId {
    pub trust_domain: String,
    pub path: String,
}

impl SpiffeId {
    /// Parses an ID by the SPIFFE ID rules: a lowercase trust domain and non-empty path segments of
    /// letters, digits, `.`, `-` and `_` that are neither `.` nor `..`.
    pub fn parse(value: &str) -> Result<Self> {
        ensure!(value.len() <= 2048, "SPIFFE ID too long");
        let rest = value
            .strip_prefix("spiffe://")
            .context("SPIFFE ID must start with spiffe://")?;
        let (domain, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        ensure!(
            !domain.is_empty()
                && domain.len() <= 255
                && domain
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-_".contains(&b)),
            "invalid SPIFFE trust domain"
        );
        if !path.is_empty() {
            for segment in path[1..].split('/') {
                ensure!(segment_valid(segment), "invalid SPIFFE ID path segment");
            }
        }
        Ok(Self {
            trust_domain: domain.into(),
            path: path.into(),
        })
    }

    /// The role and node ID of an engine ID `/engine/<role>/<node ID>`.
    pub fn engine_node(&self) -> Option<(EngineRole, &str)> {
        let mut parts = self.path.strip_prefix("/engine/")?.split('/');
        let role = match parts.next()? {
            "search" => EngineRole::Search,
            "indexer" => EngineRole::Indexer,
            _ => return None,
        };
        let node = parts.next()?;
        (parts.next().is_none() && node.len() <= 128).then_some((role, node))
    }
}

impl std::fmt::Display for SpiffeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "spiffe://{}{}", self.trust_domain, self.path)
    }
}

/// Whether `segment` is one SPIFFE ID path segment; node IDs follow the same rule.
pub fn segment_valid(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
}

/// The checked contents of an X.509-SVID leaf.
#[derive(Clone, Debug)]
pub struct Leaf {
    pub id: SpiffeId,
    pub not_before: SystemTime,
    pub not_after: SystemTime,
}

/// Checks the X.509-SVID leaf rules: `CA:FALSE`, `digitalSignature` without `keyCertSign` or `cRLSign`, both
/// `serverAuth` and `clientAuth` when extended key usage is present, and exactly one URI SAN holding a SPIFFE ID.
/// Chain building does not enforce these.
pub fn check_leaf(der: &[u8]) -> Result<Leaf> {
    let certificate = Certificate::from_der(der).context("invalid certificate")?;
    let tbs = &certificate.tbs_certificate;
    let (mut usage, mut uris) = (None, Vec::new());
    for extension in tbs.extensions.iter().flatten() {
        let value = extension.extn_value.as_bytes();
        if extension.extn_id == BasicConstraints::OID {
            ensure!(
                !BasicConstraints::from_der(value)?.ca,
                "a workload certificate must not be a CA"
            );
        } else if extension.extn_id == KeyUsage::OID {
            usage = Some(KeyUsage::from_der(value)?);
        } else if extension.extn_id == ExtendedKeyUsage::OID {
            let extended = ExtendedKeyUsage::from_der(value)?;
            ensure!(
                extended.0.contains(&SERVER_AUTH) && extended.0.contains(&CLIENT_AUTH),
                "a workload certificate's extended key usage must include serverAuth and clientAuth"
            );
        } else if extension.extn_id == SubjectAltName::OID {
            for name in SubjectAltName::from_der(value)?.0 {
                if let GeneralName::UniformResourceIdentifier(uri) = name {
                    uris.push(uri.as_str().to_owned());
                }
            }
        }
    }
    let usage = usage.context("a workload certificate needs key usage")?;
    ensure!(
        usage.digital_signature() && !usage.key_cert_sign() && !usage.crl_sign(),
        "a workload certificate's key usage must be digitalSignature without keyCertSign or cRLSign"
    );
    let [uri] = uris.as_slice() else {
        bail!("a workload certificate needs exactly one URI name");
    };
    Ok(Leaf {
        id: SpiffeId::parse(uri)?,
        not_before: tbs.validity.not_before.to_system_time(),
        not_after: tbs.validity.not_after.to_system_time(),
    })
}

/// A loaded identity: the certificate chain and key, and the engine ID its leaf names.
pub struct Identity {
    pub key: Arc<CertifiedKey>,
    pub leaf: Leaf,
    pub role: EngineRole,
    pub node_id: String,
    files: (Vec<u8>, Vec<u8>),
}

impl Identity {
    fn parse(certificate: Vec<u8>, key: Vec<u8>) -> Result<Self> {
        let chain = CertificateDer::pem_slice_iter(&certificate)
            .collect::<Result<Vec<_>, _>>()
            .context("invalid workload certificate PEM")?;
        ensure!(
            !chain.is_empty() && chain.len() <= 4,
            "the workload certificate file must hold the leaf and at most three intermediates"
        );
        let private = PrivateKeyDer::from_pem_slice(&key).context("invalid workload key PEM")?;
        let signing = tls::provider()
            .key_provider
            .load_private_key(private)
            .context("unsupported workload key")?;
        let leaf = check_leaf(&chain[0])?;
        let certified = CertifiedKey::new(chain, signing);
        certified
            .keys_match()
            .context("the workload key does not match its certificate")?;
        let (role, node_id) = leaf.id.engine_node().context(
            "the workload certificate does not name an engine node (/engine/<role>/<node ID>)",
        )?;
        let node_id = node_id.to_owned();
        Ok(Self {
            key: Arc::new(certified),
            leaf,
            role,
            node_id,
            files: (certificate, key),
        })
    }
}

/// The trusted CA bundle.
pub struct Trust {
    pub roots: Arc<RootCertStore>,
    certificates: Vec<CertificateDer<'static>>,
    file: Vec<u8>,
}

impl Trust {
    fn parse(file: Vec<u8>) -> Result<Self> {
        let certificates = CertificateDer::pem_slice_iter(&file)
            .collect::<Result<Vec<_>, _>>()
            .context("invalid trust bundle PEM")?;
        ensure!(
            !certificates.is_empty(),
            "the trust bundle holds no certificates"
        );
        let mut roots = RootCertStore::empty();
        for certificate in &certificates {
            roots
                .add(certificate.clone())
                .context("invalid CA certificate in the trust bundle")?;
        }
        Ok(Self {
            roots: Arc::new(roots),
            certificates,
            file,
        })
    }

    /// Whether every CA of `other` is still in this bundle.
    fn contains_all(&self, other: &Trust) -> bool {
        other
            .certificates
            .iter()
            .all(|c| self.certificates.contains(c))
    }

    /// Checks that `chain` builds to a CA of this bundle with `serverAuth`, valid at `now`.
    pub fn verify(&self, chain: &[CertificateDer<'_>], now: UnixTime) -> Result<(), rustls::Error> {
        let (leaf, intermediates) = chain
            .split_first()
            .ok_or(rustls::Error::NoCertificatesPresented)?;
        rustls::client::verify_server_cert_signed_by_trust_anchor(
            &ParsedCertificate::try_from(leaf)?,
            &self.roots,
            intermediates,
            now,
            tls::provider().signature_verification_algorithms.all,
        )
    }
}

/// The identity and trust in use, with the generations that callers compare.
pub struct Current {
    pub identity: Arc<Identity>,
    pub trust: Arc<Trust>,
    /// Advances when the trust bundle changes; cached peer verifiers are rebuilt on it.
    pub trust_generation: u64,
    /// Advances when the identity changes or a CA leaves the bundle; outgoing channels are rebuilt on it.
    pub channel_generation: u64,
}

/// Files of the identity and the trust bundle.
#[derive(Clone, Debug)]
pub struct IdentityFiles {
    pub certificate: PathBuf,
    pub key: PathBuf,
    pub trust_bundle: PathBuf,
}

/// The reloading identity and trust of one engine process.
pub struct Credentials {
    files: IdentityFiles,
    role: EngineRole,
    current: RwLock<Arc<Current>>,
    problems: Mutex<Problems>,
    channels: tokio::sync::watch::Sender<u64>,
}

#[derive(Default)]
struct Problems {
    identity: Option<String>,
    trust: Option<String>,
    /// Why the identity in use did not chain to the bundle in use at the last reload, without the verification time.
    chain: Option<rustls::Error>,
}

impl Credentials {
    /// Loads both file sets for a process of `role`. Startup fails only when the process cannot establish its
    /// identity: a file cannot be read or parsed, the key does not match the certificate, or the certificate names no
    /// engine node or another role. The chain is checked by [`Self::reload`], so restarts never loop on a certificate
    /// that only a replacement fixes.
    pub fn load(files: IdentityFiles, role: EngineRole) -> Result<Arc<Self>> {
        let trust = Trust::parse(read(&files.trust_bundle)?)
            .with_context(|| format!("trust bundle {}", files.trust_bundle.display()))?;
        let identity = Identity::parse(read(&files.certificate)?, read(&files.key)?)
            .with_context(|| format!("workload certificate {}", files.certificate.display()))?;
        ensure!(
            identity.role == role,
            "the workload certificate names an engine {} node, not a {} node",
            identity.role.segment(),
            role.segment()
        );
        let (channels, _) = tokio::sync::watch::channel(0);
        Ok(Arc::new(Self {
            files,
            role,
            current: RwLock::new(Arc::new(Current {
                identity: Arc::new(identity),
                trust: Arc::new(trust),
                trust_generation: 0,
                channel_generation: 0,
            })),
            problems: Mutex::default(),
            channels,
        }))
    }

    pub fn current(&self) -> Arc<Current> {
        self.current.read().expect("credentials").clone()
    }

    /// The node ID the certificate names; it stays fixed for the life of the process.
    pub fn node_id(&self) -> String {
        self.current().identity.node_id.clone()
    }

    pub fn trust_domain(&self) -> String {
        self.current().identity.leaf.id.trust_domain.clone()
    }

    /// Notified with the channel generation whenever outgoing channels must be rebuilt.
    pub fn channel_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.channels.subscribe()
    }

    /// Rereads both file sets and returns the problems that make the process unready, if any.
    pub fn reload(&self) -> Option<String> {
        let mut problems = self.problems.lock().expect("credential problems");
        let before = self.current();
        let (mut trust, mut trust_generation) = (before.trust.clone(), before.trust_generation);
        let mut retire = false;
        match read(&self.files.trust_bundle).and_then(|file| {
            if file == before.trust.file {
                Ok(None)
            } else {
                Trust::parse(file).map(Some)
            }
        }) {
            Ok(Some(next)) => {
                retire |= !next.contains_all(&before.trust);
                trust = Arc::new(next);
                trust_generation += 1;
                problems.trust = None;
                tracing::info!(name: "workload_trust_reload", path = %self.files.trust_bundle.display(),
                    "trust bundle replaced");
            }
            Ok(None) => problems.trust = None,
            Err(error) => {
                tracing::error!(name: "workload_identity_reload", path = %self.files.trust_bundle.display(),
                    error = %error, "trust bundle update refused; the last loaded bundle stays in use");
                problems.trust = Some(format!("trust bundle update refused: {error}"));
            }
        }
        let mut identity = before.identity.clone();
        match self.read_identity(&before.identity) {
            Ok(Some(next)) => {
                identity = Arc::new(next);
                retire = true;
                problems.identity = None;
                tracing::info!(name: "workload_identity_reload", path = %self.files.certificate.display(),
                    "workload certificate replaced");
            }
            Ok(None) => problems.identity = None,
            Err(error) => {
                tracing::error!(name: "workload_identity_reload", path = %self.files.certificate.display(),
                    error = %error, "workload certificate update refused; the last loaded certificate stays in use");
                problems.identity = Some(format!("workload certificate update refused: {error}"));
            }
        }
        let failure = trust.verify(&identity.key.cert, UnixTime::now()).err();
        let chain = failure
            .as_ref()
            .map(|e| format!("the workload certificate does not chain to the trust bundle: {e}"));
        let kind = failure.as_ref().map(without_time);
        if kind != problems.chain {
            match &chain {
                Some(error) => {
                    tracing::error!(name: "workload_identity_chain", path = %self.files.certificate.display(),
                    error = %error, "the workload certificate fails readiness")
                }
                None => {
                    tracing::info!(name: "workload_identity_chain", path = %self.files.certificate.display(),
                    "the workload certificate chains to the trust bundle again")
                }
            }
            problems.chain = kind;
        }
        if trust_generation != before.trust_generation || !Arc::ptr_eq(&identity, &before.identity)
        {
            let channel_generation = before.channel_generation + u64::from(retire);
            *self.current.write().expect("credentials") = Arc::new(Current {
                identity,
                trust,
                trust_generation,
                channel_generation,
            });
            if retire {
                self.channels.send_replace(channel_generation);
            }
        }
        [problems.identity.clone(), problems.trust.clone(), chain]
            .into_iter()
            .flatten()
            .reduce(|a, b| format!("{a}; {b}"))
    }

    fn read_identity(&self, before: &Identity) -> Result<Option<Identity>> {
        let (certificate, key) = self.read_pair()?;
        if (&certificate, &key) == (&before.files.0, &before.files.1) {
            return Ok(None);
        }
        let next = Identity::parse(certificate, key)?;
        ensure!(
            next.role == self.role && next.node_id == before.node_id,
            "the new certificate names {}, not this process's engine node",
            next.leaf.id
        );
        ensure!(
            next.leaf.id.trust_domain == before.leaf.id.trust_domain,
            "the new certificate names another trust domain"
        );
        Ok(Some(next))
    }

    /// Reads the certificate and key as one pair: an issuer replaces both together (a Kubernetes secret volume
    /// swaps a symbolic link), so a certificate that changed while the key was read is read again.
    fn read_pair(&self) -> Result<(Vec<u8>, Vec<u8>)> {
        for _ in 0..3 {
            let certificate = read(&self.files.certificate)?;
            let key = read(&self.files.key)?;
            if read(&self.files.certificate)? == certificate {
                return Ok((certificate, key));
            }
        }
        bail!("the workload certificate kept changing while it was read")
    }

    /// At startup and then every [`RELOAD_INTERVAL`] until `stop`, rereads the files and checks the watched
    /// certificates, recording both results in `readiness`.
    pub fn monitor(
        self: Arc<Self>,
        mut certificates: Checker,
        readiness: Arc<Readiness>,
        stop: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(RELOAD_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = interval.tick() => {
                        readiness.set_identity(self.reload());
                        readiness.set_certificates(certificates.check(SystemTime::now()));
                    }
                }
            }
        })
    }
}

/// `error` without the verification time that expiry errors carry, so that one condition compares equal across reloads.
fn without_time(error: &rustls::Error) -> rustls::Error {
    use rustls::{CertificateError, Error::InvalidCertificate};
    match error {
        InvalidCertificate(CertificateError::ExpiredContext { .. }) => {
            InvalidCertificate(CertificateError::Expired)
        }
        InvalidCertificate(CertificateError::NotValidYetContext { .. }) => {
            InvalidCertificate(CertificateError::NotValidYet)
        }
        other => other.clone(),
    }
}

fn read(path: &Path) -> Result<Vec<u8>> {
    crate::durable::read(path, MAX_FILE_BYTES)
        .with_context(|| format!("reading {}", path.display()))
}
