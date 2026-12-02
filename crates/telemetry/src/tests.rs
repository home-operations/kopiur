use super::*;

#[test]
fn metrics_provider_builds_offline_and_gathers() {
    // No OTLP endpoint: prometheus-only path, fully offline.
    let mp = MetricsProvider::build("kopiur-test", None).expect("build offline");
    let counter = mp.meter().u64_counter("kopiur_test_total").build();
    counter.add(1, &[opentelemetry::KeyValue::new("kind", "Snapshot")]);
    let text = String::from_utf8(mp.gather()).expect("utf8 exposition");
    assert!(
        text.contains("kopiur_test_total"),
        "exposition missing counter: {text}"
    );
}

/// Regression test for GitHub issue #175: the OTel SDK's default
/// per-instrument cardinality limit (2000 attribute sets) silently
/// collapses every series past the limit into a single
/// `otel.metric.overflow=true` point. Busy clusters (e.g. 559 Snapshots ×
/// 6 phases ≈ 3,354 attribute sets on `kopiur_resource_phase` alone)
/// blow past 2000, so per-CR series vanish. This exercises 2500 distinct
/// attribute sets (> 2000) on a `kopiur_`-prefixed instrument and asserts
/// every series survives with no overflow series present.
#[test]
fn per_resource_instrument_cardinality_exceeds_default_limit() {
    let mp = MetricsProvider::build("kopiur-test", None).expect("build offline");
    // Same instrument kind the controller actually uses for this metric
    // (crates/controller/src/metrics/observers.rs) — an `i64_gauge`, which the
    // prometheus exporter exposes under the exact instrument name (unlike
    // counters, which get a `_total` suffix).
    let gauge = mp.meter().i64_gauge("kopiur_resource_phase").build();
    const N: usize = 2500;
    for i in 0..N {
        gauge.record(
            1,
            &[opentelemetry::KeyValue::new("name", format!("res-{i}"))],
        );
    }
    let text = String::from_utf8(mp.gather()).expect("utf8 exposition");

    let series_count = text
        .lines()
        .filter(|l| l.starts_with("kopiur_resource_phase{"))
        .count();
    assert_eq!(
        series_count, N,
        "expected all {N} distinct attribute sets to be present as series, got {series_count}"
    );
    assert!(
        !text.contains("otel_metric_overflow") && !text.contains("otel.metric.overflow"),
        "overflow series present; cardinality limit was not raised: {text}"
    );
}

#[test]
fn log_format_parses_text_json_and_degrades_unknown() {
    // Default / explicit text variants → Text, no degrade message.
    for v in ["", "text", "TEXT", " plain ", "fmt"] {
        assert_eq!(LogFormat::parse(v), (LogFormat::Text, None), "input {v:?}");
    }
    // json (case-insensitive) → Json, no degrade message.
    assert_eq!(LogFormat::parse("json"), (LogFormat::Json, None));
    assert_eq!(LogFormat::parse("JSON"), (LogFormat::Json, None));
    // Unknown non-empty value → Text, carries the offending string so the
    // caller can warn.
    let (fmt, bad) = LogFormat::parse("yaml");
    assert_eq!(fmt, LogFormat::Text);
    assert_eq!(bad.as_deref(), Some("yaml"));
}

#[test]
fn log_format_from_env_defaults_to_text_when_unset() {
    let prev = std::env::var(env::KOPIUR_LOG_FORMAT).ok();
    unsafe { std::env::remove_var(env::KOPIUR_LOG_FORMAT) };
    assert_eq!(LogFormat::from_env(), (LogFormat::Text, None));
    if let Some(v) = prev {
        unsafe { std::env::set_var(env::KOPIUR_LOG_FORMAT, v) };
    }
}

#[test]
fn otlp_disabled_when_endpoint_unset() {
    // Snapshot + clear the env so the test is deterministic regardless of
    // the runner's environment.
    let prev = std::env::var(env::OTEL_EXPORTER_OTLP_ENDPOINT).ok();
    unsafe { std::env::remove_var(env::OTEL_EXPORTER_OTLP_ENDPOINT) };
    assert!(OtlpConfig::from_env().unwrap().is_none());
    if let Some(v) = prev {
        unsafe { std::env::set_var(env::OTEL_EXPORTER_OTLP_ENDPOINT, v) };
    }
}

/// A `MakeWriter` that captures everything written into a shared buffer, so a
/// test can assert what the fmt layer actually emitted.
#[derive(Clone)]
struct CaptureWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CaptureWriter {
    type Writer = CaptureWriter;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Regression guard for the silent-logs bug: the no-OTLP layer stack (an
/// fmt layer + ZERO OTLP layers) MUST still emit. Before the fix, the OTLP
/// layers were attached as a separate **empty** `Vec`, whose `register_callsite`
/// returns `Interest::never()` and disabled every event for the whole
/// subscriber (while `try_init()` happily returned `Ok`). This exercises the
/// exact production assembly via `build_layers` against a scoped dispatcher,
/// so it fails if anyone reintroduces an empty outer layer.
#[test]
fn no_otlp_layer_stack_still_emits() {
    use tracing_subscriber::prelude::*;

    let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let writer = CaptureWriter(buf.clone());

    // Same call as production's no-OTLP path: fmt first, no OTLP layers.
    let layers = build_layers(LogFormat::Text, writer, false, Vec::new());
    let subscriber = tracing_subscriber::registry()
        .with(layers)
        .with(tracing_subscriber::EnvFilter::new("info"));

    tracing::subscriber::with_default(subscriber, || {
        tracing::info!("PROBE-LINE-9f3a");
    });

    let out = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
    assert!(
        out.contains("PROBE-LINE-9f3a"),
        "no-OTLP subscriber emitted nothing (empty-outer-layer regression); captured: {out:?}"
    );
}
