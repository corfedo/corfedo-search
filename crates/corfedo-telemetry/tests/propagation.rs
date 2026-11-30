use opentelemetry::trace::{TraceContextExt, TracerProvider};
use tower::{Layer, ServiceExt};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::layer::SubscriberExt;
#[tokio::test]
async fn grpc_trace_parent_and_outbound_metadata_preserve_context() {
    opentelemetry::global::set_text_map_propagator(
        opentelemetry_sdk::propagation::TraceContextPropagator::new(),
    );
    let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder().build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("corfedo-test")));
    let _guard = tracing::subscriber::set_default(subscriber);
    let inner = tower::service_fn(|_: http::Request<()>| async {
        let context = tracing::Span::current().context();
        assert_eq!(
            context.span().span_context().trace_id().to_string(),
            "4bf92f3577b34da6a3ce929d0e0e4736"
        );
        let mut outgoing = tonic::Request::new(());
        corfedo_telemetry::propagation::inject(&mut outgoing);
        assert!(
            outgoing
                .metadata()
                .get("traceparent")
                .unwrap()
                .to_str()
                .unwrap()
                .contains("4bf92f3577b34da6a3ce929d0e0e4736")
        );
        Ok::<_, std::convert::Infallible>(())
    });
    let service = corfedo_telemetry::propagation::GrpcTraceLayer.layer(inner);
    let request = http::Request::builder()
        .uri("/corfedo.engine.v1.EngineQuery/Search")
        .header(
            "traceparent",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        )
        .body(())
        .unwrap();
    service.oneshot(request).await.unwrap();
}
