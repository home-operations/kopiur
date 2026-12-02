use super::*;

#[test]
fn invalid_endpoint_message_is_actionable() {
    let err = TelemetryError::InvalidOtlpEndpoint {
        value: "://nope".into(),
        source: url::Url::parse("://nope").unwrap_err(),
    };
    let msg = err.to_string();
    assert!(msg.contains("OTEL_EXPORTER_OTLP_ENDPOINT"));
    assert!(msg.contains("4317"), "should suggest the gRPC port: {msg}");
    assert!(
        msg.contains("unset"),
        "should offer the disable path: {msg}"
    );
}

#[test]
fn unsupported_protocol_names_the_fix() {
    let err = TelemetryError::UnsupportedProtocol {
        value: "http/protobuf".into(),
    };
    let msg = err.to_string();
    assert!(msg.contains("grpc"), "should point at grpc: {msg}");
    assert!(msg.contains("4317"));
}

#[test]
fn exporter_build_names_the_signal() {
    let err = TelemetryError::ExporterBuild {
        signal: Signal::Traces,
        source: "boom".into(),
    };
    assert!(err.to_string().contains("traces"));
}
