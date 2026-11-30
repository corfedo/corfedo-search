//! Structured tracing configuration for engine processes.
use tracing_subscriber::{EnvFilter, Registry, layer::SubscriberExt};

pub const FILTER_ENV: &str = "CORFEDO_LOG";
pub const METRIC_PREFIX: &str = "corfedo_";
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineRole {
    Search,
    Indexer,
}

impl EngineRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Search => "corfedo-search",
            Self::Indexer => "corfedo-indexer",
        }
    }
}

/// Returns a subscriber; process composition owns global installation and sinks.
pub fn subscriber(
    filter: &str,
) -> Result<impl tracing::Subscriber + Send + Sync, tracing_subscriber::filter::ParseError> {
    let filter = EnvFilter::try_new(filter)?;
    Ok(Registry::default()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().json()))
}

pub mod propagation;
/// Installs JSON events and W3C trace context for a single process role.
pub fn install(
    role: EngineRole,
    filter: &str,
) -> Result<opentelemetry_sdk::trace::SdkTracerProvider, Box<dyn std::error::Error + Send + Sync>> {
    use opentelemetry::trace::TracerProvider;
    let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
        .with_resource(
            opentelemetry_sdk::Resource::builder()
                .with_service_name(role.as_str())
                .build(),
        )
        .build();
    opentelemetry::global::set_text_map_propagator(
        opentelemetry_sdk::propagation::TraceContextPropagator::new(),
    );
    let subscriber = Registry::default()
        .with(EnvFilter::try_new(filter)?)
        .with(tracing_subscriber::fmt::layer().json())
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer(role.as_str())));
    tracing::subscriber::set_global_default(subscriber)?;
    Ok(provider)
}
