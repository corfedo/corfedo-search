//! Mutual TLS of engine connections. Both sides present the process's current workload identity, selected per
//! handshake, and accept a peer only when its certificate chains to the current trust bundle, meets the X.509-SVID
//! leaf rules and names one of the accepted SPIFFE IDs. Host names are not checked: the SPIFFE ID names the peer.
use crate::identity::{Credentials, check_leaf};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig,
    SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::{
        ClientHello, ParsedCertificate, ResolvesServerCert, WebPkiClientVerifier,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
    sign::CertifiedKey,
};
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    task::{Context, Poll},
    time::Duration,
};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

/// The longest a TLS handshake on the search listener may take.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The process's TLS provider. S3 builds also link aws-lc-rs, so rustls cannot choose one by itself.
pub fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| Arc::new(rustls::crypto::ring::default_provider()))
        .clone()
}

/// Serves and presents the current identity's certificate.
struct IdentityResolver(Arc<Credentials>);
impl std::fmt::Debug for IdentityResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IdentityResolver")
    }
}

impl ResolvesServerCert for IdentityResolver {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.current().identity.key.clone())
    }
}

impl rustls::client::ResolvesClientCert for IdentityResolver {
    fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        Some(self.0.current().identity.key.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// Accepts peers by SPIFFE ID under the current trust bundle.
struct PeerVerifier {
    credentials: Arc<Credentials>,
    accepted: Arc<[String]>,
    clients: Mutex<Option<(u64, Arc<dyn ClientCertVerifier>)>>,
}

impl std::fmt::Debug for PeerVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerVerifier")
            .field("accepted", &self.accepted)
            .finish()
    }
}

impl PeerVerifier {
    fn new(credentials: Arc<Credentials>, accepted: &[String]) -> Self {
        Self {
            credentials,
            accepted: accepted.into(),
            clients: Mutex::new(None),
        }
    }

    fn check_identity(&self, end_entity: &CertificateDer<'_>) -> Result<(), Error> {
        let leaf = check_leaf(end_entity).map_err(|error| {
            Error::InvalidCertificate(CertificateError::Other(rustls::OtherError(Arc::new(
                io::Error::other(error.to_string()),
            ))))
        })?;
        let id = leaf.id.to_string();
        if self.accepted.contains(&id) {
            Ok(())
        } else {
            tracing::warn!(name: "corfedo_peer_refused", peer = id, "TLS peer identity is not accepted");
            Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    /// The client certificate verifier of the current trust bundle, rebuilt when the bundle changes.
    fn clients(&self) -> Result<Arc<dyn ClientCertVerifier>, Error> {
        let current = self.credentials.current();
        let mut cached = self.clients.lock().expect("client verifier");
        if let Some((generation, verifier)) = cached.as_ref()
            && *generation == current.trust_generation
        {
            return Ok(verifier.clone());
        }
        let verifier: Arc<dyn ClientCertVerifier> =
            WebPkiClientVerifier::builder_with_provider(current.trust.roots.clone(), provider())
                .build()
                .map_err(|e| Error::General(e.to_string()))?;
        *cached = Some((current.trust_generation, verifier.clone()));
        Ok(verifier)
    }
}

impl ServerCertVerifier for PeerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        rustls::client::verify_server_cert_signed_by_trust_anchor(
            &ParsedCertificate::try_from(end_entity)?,
            &self.credentials.current().trust.roots,
            intermediates,
            now,
            provider().signature_verification_algorithms.all,
        )?;
        self.check_identity(end_entity)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            certificate,
            signature,
            &provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            certificate,
            signature,
            &provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

impl ClientCertVerifier for PeerVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.clients()?
            .verify_client_cert(end_entity, intermediates, now)?;
        self.check_identity(end_entity)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        ServerCertVerifier::verify_tls12_signature(self, message, certificate, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        ServerCertVerifier::verify_tls13_signature(self, message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ServerCertVerifier::supported_verify_schemes(self)
    }
}

/// Server settings that require a client certificate naming one of `callers`.
pub fn server_config(
    credentials: Arc<Credentials>,
    callers: &[String],
) -> anyhow::Result<Arc<ServerConfig>> {
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(Arc::new(PeerVerifier::new(credentials.clone(), callers)))
        .with_cert_resolver(Arc::new(IdentityResolver(credentials)));
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(Arc::new(config))
}

/// Client settings that accept a server naming one of `servers`.
pub fn client_config(
    credentials: Arc<Credentials>,
    servers: &[String],
) -> anyhow::Result<Arc<ClientConfig>> {
    let mut config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PeerVerifier::new(credentials.clone(), servers)))
        .with_client_cert_resolver(Arc::new(IdentityResolver(credentials)));
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(Arc::new(config))
}

/// Connects channels over TCP and TLS with `config`. The channel's endpoint URI carries `http`, so tonic adds no
/// TLS of its own; requests carry the `https` origin.
#[derive(Clone)]
pub struct Connector(Arc<ClientConfig>);
impl Connector {
    pub fn new(config: Arc<ClientConfig>) -> Self {
        Self(config)
    }
}
type Connected = hyper_util::rt::TokioIo<tokio_rustls::client::TlsStream<TcpStream>>;
impl tonic::codegen::Service<tonic::codegen::http::Uri> for Connector {
    type Response = Connected;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<Connected>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: tonic::codegen::http::Uri) -> Self::Future {
        let config = self.0.clone();
        Box::pin(async move {
            let host = uri
                .host()
                .ok_or_else(|| io::Error::other("endpoint has no host"))?
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_owned();
            let port = uri.port_u16().unwrap_or(443);
            let tcp = TcpStream::connect((host.as_str(), port)).await?;
            tcp.set_nodelay(true)?;
            let name = ServerName::try_from(host).map_err(io::Error::other)?;
            let tls = tokio_rustls::TlsConnector::from(config)
                .connect(name, tcp)
                .await?;
            Ok(hyper_util::rt::TokioIo::new(tls))
        })
    }
}

/// The TLS connections accepted on `listener` until `stop`. Handshakes run concurrently, each bounded by
/// [`HANDSHAKE_TIMEOUT`]; a failed handshake closes its connection without ending the listener.
pub fn incoming(
    listener: TcpListener,
    config: Arc<ServerConfig>,
    stop: CancellationToken,
) -> tokio_stream::wrappers::ReceiverStream<io::Result<tokio_rustls::server::TlsStream<TcpStream>>>
{
    let (send, receive) = tokio::sync::mpsc::channel(64);
    tokio::spawn(async move {
        let acceptor = tokio_rustls::TlsAcceptor::from(config);
        loop {
            let accepted = tokio::select! {
                _ = stop.cancelled() => return,
                accepted = listener.accept() => accepted,
            };
            let (tcp, peer) = match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    tracing::warn!(name: "corfedo_accept_failed", error = %error, "accepting a connection failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            // Responses spanning several segments would otherwise wait for the peer's delayed acknowledgement.
            let _ = tcp.set_nodelay(true);
            let (acceptor, send) = (acceptor.clone(), send.clone());
            tokio::spawn(async move {
                match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await {
                    Ok(Ok(tls)) => {
                        let _ = send.send(Ok(tls)).await;
                    }
                    Ok(Err(error)) => {
                        tracing::debug!(name: "corfedo_tls_handshake_failed", %peer, error = %error,
                        "TLS handshake failed")
                    }
                    Err(_) => tracing::debug!(name: "corfedo_tls_handshake_failed", %peer,
                        "TLS handshake timed out"),
                }
            });
        }
    });
    tokio_stream::wrappers::ReceiverStream::new(receive)
}
