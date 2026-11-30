//! Test TLS material made with the `openssl` command: a CA and X.509-SVIDs signed by it for the controlled
//! platform (Control), a Gateway, a search node and an indexer, each also valid for `localhost` and `127.0.0.1`.
#![allow(dead_code)]
use std::{
    path::{Path, PathBuf},
    process::Command,
};

pub const TRUST_DOMAIN: &str = "corfedo.test";
pub const CONTROL_ID: &str = "spiffe://corfedo.test/profile/control";
pub const GATEWAY_ID: &str = "spiffe://corfedo.test/profile/gateway";
pub const NODE_ID: &str = "corfedo-test";

/// A certificate and its key.
#[derive(Clone)]
pub struct Pair {
    pub certificate: PathBuf,
    pub key: PathBuf,
}

pub struct Material {
    dir: PathBuf,
    pub ca: PathBuf,
    ca_key: PathBuf,
    pub control: Pair,
    pub gateway: Pair,
    pub search: Pair,
    pub indexer: Pair,
}

impl Material {
    /// Writes a new CA and the four identities into `dir`.
    pub fn generate(dir: &Path) -> Self {
        std::fs::create_dir_all(dir).unwrap();
        let ca = dir.join("ca.crt");
        let ca_key = dir.join("ca.key");
        openssl(
            Command::new("openssl")
                .args(["req", "-x509", "-days", "2", "-subj", "/CN=Corfedo Test CA"])
                .args(EC)
                .args(["-addext", "basicConstraints=critical,CA:TRUE"])
                .args(["-addext", "keyUsage=critical,keyCertSign"])
                .arg("-keyout")
                .arg(&ca_key)
                .arg("-out")
                .arg(&ca),
        );
        let mut material = Self {
            dir: dir.into(),
            ca,
            ca_key,
            control: Pair::empty(),
            gateway: Pair::empty(),
            search: Pair::empty(),
            indexer: Pair::empty(),
        };
        material.control = material.issue("control", CONTROL_ID);
        material.gateway = material.issue("gateway", GATEWAY_ID);
        material.search = material.issue("search", &engine_id("search", NODE_ID));
        material.indexer = material.issue("indexer", &engine_id("indexer", NODE_ID));
        material
    }

    /// Issues an X.509-SVID naming `uri` with both TLS usages.
    pub fn issue(&self, name: &str, uri: &str) -> Pair {
        self.issue_valid(name, uri, &["-days", "2"])
    }

    /// Issues an X.509-SVID naming `uri` with both TLS usages and the given `openssl x509` validity arguments.
    pub fn issue_valid(&self, name: &str, uri: &str, validity: &[&str]) -> Pair {
        self.issue_signed(
            name,
            &format!(
                "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n\
                 extendedKeyUsage=serverAuth,clientAuth\nsubjectAltName=URI:{uri},DNS:localhost,IP:127.0.0.1\n"
            ),
            validity,
        )
    }

    /// Issues a certificate with the given OpenSSL extension lines, for leaf rule tests.
    pub fn issue_with(&self, name: &str, extensions: &str) -> Pair {
        self.issue_signed(name, extensions, &["-days", "2"])
    }

    fn issue_signed(&self, name: &str, extensions: &str, validity: &[&str]) -> Pair {
        let certificate = self.dir.join(format!("{name}.crt"));
        let key = self.dir.join(format!("{name}.key"));
        let request = self.dir.join(format!("{name}.csr"));
        let file = self.dir.join(format!("{name}.ext"));
        std::fs::write(&file, extensions).unwrap();
        openssl(
            Command::new("openssl")
                .args(["req", "-new", "-subj", &format!("/CN={name}")])
                .args(EC)
                .arg("-keyout")
                .arg(&key)
                .arg("-out")
                .arg(&request),
        );
        openssl(
            Command::new("openssl")
                .args(["x509", "-req"])
                .args(validity)
                .arg("-set_serial")
                .arg(format!("0x{}", uuid::Uuid::new_v4().simple()))
                .arg("-in")
                .arg(&request)
                .arg("-CA")
                .arg(&self.ca)
                .arg("-CAkey")
                .arg(&self.ca_key)
                .arg("-extfile")
                .arg(&file)
                .arg("-out")
                .arg(&certificate),
        );
        Pair { certificate, key }
    }

    /// The controlled platform's listener: Control's identity, client certificates required under this CA.
    pub fn server(&self) -> tonic::transport::ServerTlsConfig {
        tonic::transport::ServerTlsConfig::new()
            .identity(self.control.identity())
            .client_ca_root(self.certificate_authority())
    }

    /// A Gateway's client settings: its identity, trusting only this CA.
    pub fn client(&self) -> tonic::transport::ClientTlsConfig {
        self.client_as(&self.gateway)
    }

    /// Client settings presenting `pair`, trusting only this CA.
    pub fn client_as(&self, pair: &Pair) -> tonic::transport::ClientTlsConfig {
        tonic::transport::ClientTlsConfig::new()
            .ca_certificate(self.certificate_authority())
            .identity(pair.identity())
    }

    fn certificate_authority(&self) -> tonic::transport::Certificate {
        tonic::transport::Certificate::from_pem(std::fs::read(&self.ca).unwrap())
    }

    /// A lazily connecting Gateway channel to a TLS endpoint served with this material.
    pub fn channel(&self, address: std::net::SocketAddr) -> tonic::transport::Channel {
        tonic::transport::Endpoint::from_shared(format!("https://{address}"))
            .unwrap()
            .tls_config(self.client())
            .unwrap()
            .connect_lazy()
    }
}

impl Pair {
    fn empty() -> Self {
        Self {
            certificate: PathBuf::new(),
            key: PathBuf::new(),
        }
    }

    pub fn identity(&self) -> tonic::transport::Identity {
        tonic::transport::Identity::from_pem(
            std::fs::read(&self.certificate).unwrap(),
            std::fs::read(&self.key).unwrap(),
        )
    }

    pub fn config(&self) -> corfedo_runtime::IdentityConfig {
        corfedo_runtime::IdentityConfig {
            certificate: self.certificate.clone(),
            key: self.key.clone(),
        }
    }
}

pub fn engine_id(role: &str, node: &str) -> String {
    format!("spiffe://{TRUST_DOMAIN}/engine/{role}/{node}")
}

const EC: [&str; 5] = [
    "-newkey",
    "ec",
    "-pkeyopt",
    "ec_paramgen_curve:P-256",
    "-nodes",
];

fn openssl(command: &mut Command) {
    let output = command
        .output()
        .expect("the openssl command is required for test TLS material");
    assert!(
        output.status.success(),
        "openssl: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
