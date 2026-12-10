//! The two bound instrument shapes — [`BoundGauge`] (last value wins) and
//! [`BoundCounter`] (monotonic sum) — and the [`Registry`] they enroll in. See
//! the parent module for why they exist.

use std::sync::{Arc, Mutex};

use opentelemetry::KeyValue;
use opentelemetry::metrics::Meter;

use super::{Extra, Identity, Owned, Owner, ResourceStores, Series};

/// The name, HELP text and identity labels shared by both shapes.
#[derive(Clone, Copy)]
struct Spec {
    name: &'static str,
    description: &'static str,
    identity: Identity,
}

/// Deferred registration of one bound instrument's observer.
type Pending = Box<dyn FnOnce(&Meter, &Arc<ResourceStores>) + Send>;

/// Every bound instrument enrolls here when it is constructed, and
/// [`Registry::register_all`] exports them once the stores exist.
///
/// Enrollment at construction is what makes a bound instrument impossible to
/// forget: there is no hand-kept list of instruments to register, so one cannot
/// record forever and export nothing.
#[derive(Clone, Default)]
pub(crate) struct Registry {
    pending: Arc<Mutex<Vec<Pending>>>,
}

impl Registry {
    fn enroll(&self, p: Pending) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(p);
    }

    /// Register every enrolled instrument's observer against `stores`. A
    /// second call registers nothing (the list is drained), so the instruments
    /// can never be exported twice.
    pub(crate) fn register_all(&self, m: &Meter, stores: &Arc<ResourceStores>) {
        let pending = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        for p in pending {
            p(m, stores);
        }
    }
}

/// Hand `series` its stores (so writes can prune too), and return the
/// callback body that observes its live points.
fn observe_live<T: Copy + Send + Sync + 'static>(
    series: &Arc<Series<T>>,
    stores: &Arc<ResourceStores>,
    identity: Identity,
) -> impl Fn() -> Vec<(Vec<KeyValue>, T)> + Send + Sync + 'static {
    // `set` only fails if this series was already registered, which the
    // draining `register_all` rules out.
    let _ = series.live.set(Arc::clone(stores));
    let series = Arc::clone(series);
    let live = Arc::clone(stores);
    move || series.live_points(&live, identity)
}

/// A gauge whose series lives exactly as long as the object it names: the
/// reconcile sets the value, the object's presence in its store decides
/// whether it is exported. The bound replacement for a sync `Gauge<i64>`.
#[derive(Clone)]
pub(crate) struct BoundGauge {
    series: Arc<Series<i64>>,
}

impl BoundGauge {
    /// Declare the gauge and enroll it in `registry`. Nothing is exported until
    /// the registry is registered with the stores.
    pub(crate) fn new(
        registry: &Registry,
        name: &'static str,
        description: &'static str,
        identity: Identity,
    ) -> Self {
        let spec = Spec {
            name,
            description,
            identity,
        };
        let series = Arc::new(Series::new());
        let enrolled = Arc::clone(&series);
        registry.enroll(Box::new(move |m, stores| {
            let points = observe_live(&enrolled, stores, spec.identity);
            let _ = m
                .i64_observable_gauge(spec.name)
                .with_description(spec.description)
                .with_callback(move |o| {
                    for (attrs, v) in points() {
                        o.observe(v, &attrs);
                    }
                })
                .build();
        }));
        BoundGauge { series }
    }

    /// Set `obj`'s series to `value`.
    pub(crate) fn record<K: Owned>(&self, obj: &K, value: i64) {
        self.series
            .upsert(Owner::of(obj), Vec::new(), value, |v| *v = value);
    }
}

/// A counter whose series lives exactly as long as the object it names. The
/// bound replacement for a sync `Counter<u64>` labelled with an object's
/// identity. Exported under the same name with the exporter's `_total` suffix.
///
/// A counter series that disappears is a normal Prometheus series end:
/// `rate()` and `increase()` over the remaining series are unaffected.
#[derive(Clone)]
pub(crate) struct BoundCounter {
    series: Arc<Series<u64>>,
}

impl BoundCounter {
    /// Declare the counter and enroll it in `registry`.
    pub(crate) fn new(
        registry: &Registry,
        name: &'static str,
        description: &'static str,
        identity: Identity,
    ) -> Self {
        let spec = Spec {
            name,
            description,
            identity,
        };
        let series = Arc::new(Series::new());
        let enrolled = Arc::clone(&series);
        registry.enroll(Box::new(move |m, stores| {
            let points = observe_live(&enrolled, stores, spec.identity);
            let _ = m
                .u64_observable_counter(spec.name)
                .with_description(spec.description)
                .with_callback(move |o| {
                    for (attrs, v) in points() {
                        o.observe(v, &attrs);
                    }
                })
                .build();
        }));
        BoundCounter { series }
    }

    /// How many points are held (live or not yet pruned), for tests.
    #[cfg(test)]
    pub(crate) fn held_points(&self) -> usize {
        self.series.lock().len()
    }

    /// Add `n` to `obj`'s series carrying the extra (non-identity) labels.
    pub(crate) fn add<K: Owned>(&self, obj: &K, n: u64, extra: Extra) {
        self.series
            .upsert(Owner::of(obj), extra, 0, |v| *v = v.saturating_add(n));
    }
}
