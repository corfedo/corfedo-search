use crate::{CommonConfig, identity::Credentials, tls};
use corfedo_protocol::{MAX_MESSAGE_BYTES, engine as p};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tonic::{
    Request,
    transport::{Channel, Endpoint},
};

/// The longest one connection attempt to Control may take: resolving the name, the TCP connect and the TLS handshake.
/// An attempt started while Control's address answers nothing can stay unanswered after Control is back, so it is
/// given up after this time, the waiting call fails and the caller's retry opens a new connection. The time covers a
/// connect whose first two SYNs are lost (they are sent again after 1 s and 3 s) and a handshake of several round
/// trips on a slow link.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The node's client of Control's engine listener over mutual TLS. Control must present one of the configured
/// `control_ids`. The channel is rebuilt when the node's identity changes or a CA leaves its trust bundle, so new
/// calls never carry a replaced certificate; [`Platform::channel_changes`] tells streams to reopen. A connection
/// attempt is bounded by [`CONNECT_TIMEOUT`], or by the call timeout when that is shorter. The call timeout of a
/// request runs from the open connection to the response headers and does not bound the response after them.
#[derive(Clone)]
pub struct Platform {
    endpoint: Endpoint,
    credentials: Arc<Credentials>,
    control_ids: Arc<[String]>,
    channel: Arc<Mutex<(u64, Channel)>>,
    pub timeout: Duration,
}

impl Platform {
    pub fn connect(config: &CommonConfig, credentials: Arc<Credentials>) -> anyhow::Result<Self> {
        config.validate()?;
        let timeout = Duration::from_millis(config.rpc_timeout_ms.into());
        let origin: tonic::codegen::http::Uri = config.platform_endpoint.parse()?;
        // The connector adds TLS, so the channel's own URI is http; requests keep the https origin.
        let address = format!(
            "http://{}",
            origin
                .authority()
                .ok_or_else(|| anyhow::anyhow!("platform endpoint has no authority"))?
        );
        let endpoint = Endpoint::from_shared(address)?
            .origin(origin)
            .connect_timeout(CONNECT_TIMEOUT.min(timeout))
            .timeout(timeout);
        let control_ids: Arc<[String]> = config.control_ids.clone().into();
        let generation = credentials.current().channel_generation;
        let channel = build(&endpoint, &credentials, &control_ids)?;
        Ok(Self {
            endpoint,
            credentials,
            control_ids,
            channel: Arc::new(Mutex::new((generation, channel))),
            timeout,
        })
    }

    /// The channel of the current identity and trust bundle.
    pub fn channel(&self) -> Channel {
        let generation = self.credentials.current().channel_generation;
        let mut current = self.channel.lock().expect("platform channel");
        if current.0 != generation {
            match build(&self.endpoint, &self.credentials, &self.control_ids) {
                Ok(channel) => *current = (generation, channel),
                Err(error) => tracing::error!(name: "corfedo_platform_channel", error = %error,
                    "the platform channel cannot be rebuilt; the previous one stays in use"),
            }
        }
        current.1.clone()
    }

    /// Notified when the channel is rebuilt; a stream on the previous channel reopens on the new one.
    pub fn channel_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.credentials.channel_changes()
    }

    pub fn request<T>(&self, body: T) -> Request<T> {
        self.request_within(body, self.timeout)
    }

    pub fn request_within<T>(&self, body: T, timeout: Duration) -> Request<T> {
        let mut request = self.stream_request(body);
        request.set_timeout(timeout);
        request
    }

    /// The caller bounds stream establishment and owns reconnection/cancellation.
    pub fn stream_request<T>(&self, body: T) -> Request<T> {
        let mut request = Request::new(body);
        corfedo_telemetry::propagation::inject(&mut request);
        request
    }

    pub fn lifecycle(&self) -> p::engine_node_lifecycle_client::EngineNodeLifecycleClient<Channel> {
        p::engine_node_lifecycle_client::EngineNodeLifecycleClient::new(self.channel())
            .max_decoding_message_size(MAX_MESSAGE_BYTES)
            .max_encoding_message_size(MAX_MESSAGE_BYTES)
    }

    pub fn fleet(&self) -> p::engine_fleet_client::EngineFleetClient<Channel> {
        p::engine_fleet_client::EngineFleetClient::new(self.channel())
            .max_decoding_message_size(MAX_MESSAGE_BYTES)
            .max_encoding_message_size(MAX_MESSAGE_BYTES)
    }

    pub fn builds(&self) -> p::build_coordinator_client::BuildCoordinatorClient<Channel> {
        p::build_coordinator_client::BuildCoordinatorClient::new(self.channel())
            .max_decoding_message_size(MAX_MESSAGE_BYTES)
            .max_encoding_message_size(MAX_MESSAGE_BYTES)
    }
}

fn build(
    endpoint: &Endpoint,
    credentials: &Arc<Credentials>,
    control_ids: &[String],
) -> anyhow::Result<Channel> {
    let config = tls::client_config(credentials.clone(), control_ids)?;
    Ok(endpoint.connect_with_connector_lazy(tls::Connector::new(config)))
}
