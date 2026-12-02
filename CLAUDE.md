# CLAUDE.md — Kopiur

Guidance for Claude Code (and humans) working in this repository.

## What this is

**Kopiur** is a Kopia-native Kubernetes backup operator written in **Rust** on
[`kube-rs`](https://github.com/kube-rs/kube).

**Source of truth for how Kopiur behaves today is the code, not the ADRs.** For
the _current_ CRD surface, field names, defaults, and behavior, read — in order
of authority — the types under `crates/api/src/`, the generated schemas in
`deploy/crds/`, the conventions in `docs/src/content/docs/dev/`, and this file. The ADRs
(`docs/src/content/docs/adr/`) are **historical design rationale**: consult one only when you need
the _why_ behind a decision, and treat anything in them about names/fields as
possibly superseded (ADR-0004 renamed kinds/fields; ADR-0005 added features;
ADR-0001/0002 are abandoned Go drafts). Don't cite an ADR section for a fact you
can state from the code — point at the code.

The operator exposes **9 CRDs** in API group `kopiur.home-operations.com`, version `v1alpha1`:
`Repository` (ns), `ClusterRepository` (cluster), `SnapshotPolicy`, `Snapshot`,
`SnapshotSchedule`, `Restore`, `Maintenance`, `RepositoryReplication`,
`SnapshotReplication` (all ns).
It separates **recipe** (`SnapshotPolicy`) from **invocation** (`Snapshot`) from
**schedule** (`SnapshotSchedule`), makes the repository a first-class resource,
and ties a kopia snapshot's lifecycle to its `Snapshot` CR via a finalizer +
`deletionPolicy`.

## The one load-bearing idea: type-safety end-to-end

Every "exactly one of" surface in the CRDs is a Rust `enum`, so an invalid state
is unrepresentable and reconcilers `match` exhaustively. A new variant cannot
compile until every handler accounts for it. For backup software — where a
silently-unhandled case can lose user data — this is the whole reason we chose
Rust over Go. **Preserve this property in every change.** Prefer an `enum` +
exhaustive `match` over `if let`/`_ =>` catch-alls in reconcile paths.

## Workspace layout

```
crates/
  api/         CRD types, validators, identity/jitter/retention logic. NO controller deps.
  kopia/       Typed `kopia --json` models + tokio::process client.
  webhook/     axum + rustls admission webhook (imports api::validate).
  controller/  Per-CRD kube::runtime::Controller reconcilers, finalizers, referent watches.
  mover/       Job binary for kopia work (snapshot/restore/bootstrap/maintenance/verify/
               replicate/pin/delete; musl, distroless).
  ops/         Shared client-side operations (reports, matchers, browse data-plane, action
               builders) used by cli + ui.
  cli/         `kubectl kopiur` — the clap tree, rendering, and the CLI-only `--local`
               browse transport. Everything shareable lives in ops/.
  ui-model/    Wire types shared by the web console's backend and its SPA, exported to
               TypeScript with ts-rs. NO kube deps — it is the contract, not a client.
  ui/          `kopiur-ui`: the web console. axum + an impersonating kube client (every
               apiserver call is made AS the caller), the browse data plane, and the
               embedded SPA under crates/ui/web/ (pnpm + Vite).
  migrate/     Pure VolSync→kopiur translation core (restic + fork-kopia movers); kube-free.
  telemetry/   OTel-instrument-once: Prometheus pull (/metrics) + optional OTLP push.
  serve/       Shared HTTP/TLS serving (axum-server + rustls) and graceful shutdown for the
               server binaries (webhook, ui, controller).
  testkit/     Dev-dependency ONLY: hermetic mock `kube::Client` builders (tower service_fn)
               and kube error fixtures shared by unit tests. Never a `[dependencies]` entry.
  e2e/         kind-based e2e harness (mise monorepo subproject, crates/e2e/mise.toml).
  xtask/       Codegen: `cargo xtask gen-crds|gen-rbac|gen-all` → deploy/crds, deploy/rbac,
               deploy/helm/kopiur/files/{crds,dashboards}.
deploy/        Generated CRDs + RBAC, Helm chart, example manifests.
docs/src/content/docs/adr/  Architecture Decision Records — historical rationale only, may be stale on names.
docs/src/content/docs/dev/  Developer conventions (READ docs/src/content/docs/dev/api-conventions.md before editing crates/api).
```

The `api` ↔ `controller` split is deliberate: `kopiur-api` must stay free of
`tokio`/`kube::Client` so downstream tools can depend on the types alone. Do not
add controller-runtime dependencies to `crates/api`.

## Non-negotiable conventions (full detail in docs/src/content/docs/dev/api-conventions.md)

1. **Discriminated unions are externally-tagged enums** (`backend: { s3: {...} }`),
   NOT `#[serde(tag = "...")]`. Internally-tagged enums break Kubernetes
   structural-schema generation (kube's rewriter panics on the differing tag
   property). External tagging keeps full type-safety AND generates valid CRDs.
2. **No `Eq` on structs that embed `k8s-openapi` types** (`LabelSelector`,
   `ResourceRequirements`, `SecurityContext`, `JobSpec`, `Condition`, …) — they
   are `PartialEq` only. Reuse these types; don't re-invent them.
3. **Sub-objects, not leaf fields**, for every credential/policy/identity/schedule
   surface, so future fields slot in without API breakage.
4. **Optionals**: `#[serde(default, skip_serializing_if = "Option::is_none")]`.
   Status always pins `resolved.*` values, but for identity that pin is a
   mirror, not a freeze: kopia identity re-resolves from the LIVE spec +
   LIVE repository `identityDefaults` on every reconcile (`status.resolved.identity`
   reflects the latest resolution). What actually keeps an already-snapshotted
   policy/repository from silently re-identifying is the admission-time fork
   guard (`IdentityWouldFork`/`RepositoryIdentityWouldFork`), acknowledged via
   the `allow-identity-change` annotation — not a one-time pin.
5. **TypeScript never hand-declares an API shape.** Every type crossing the
   wire between `crates/ui` and its SPA lives in `crates/ui-model` and is
   exported to `crates/ui/web/src/api/types/` by `cargo xtask gen-ui-types`
   (ts-rs). A hand-written `interface` in the SPA compiles forever against a
   backend that has renamed the field — the generated file is the contract, and
   `ui-check`/`gen-check` fail if it is stale or uncommitted. Change a wire type
   ⇒ run `mise run ui-types` in the same commit.
6. **Tests parse YAML the cluster's way**: YAML → `serde_json::Value` → typed
   (see `crates/api/src/lib.rs::testutil::from_yaml`). Never `serde_saphyr::from_str`
   directly into a typed value — a YAML library's enum handling is not the wire format.
7. **Every hand-written source file is at most 500 lines** (`wc -l`, git-tracked
   `crates/**/*.{rs,ts,tsx,css}`; ts-rs output, `*.gen.ts`, `*.snap` exempt).
   `mise run file-length-check` enforces it as a hard cap — no baseline, no
   allowlist. Over the cap? Split by responsibility (a submodule per concern);
   never chunk with `include!`, `#[path]` or `partN.rs`, and **never shorten
   documentation to fit** — split instead. Tests live in their own files, never
   an inline `#[cfg(test)] mod x { … }` body: `#[cfg(test)] mod tests;` →
   `x/tests.rs`, or `x/tests/<topic>.rs` once that grows past the cap too.

## Locked technical decisions

| Concern             | Choice                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| ------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Cron                | `croner` (deterministic `H`/jitter from `(scheduleUID, slot)`; wall-clock anchor)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Identity templating | **CEL** (`cel` 0.14; `*Expr` fields), validated at admission; re-resolved live on every reconcile — `status.resolved.*` mirrors the latest resolution, it does not pin one                                                                                                                                                                                                                                                                                                                                                                                        |
| Webhook server      | `axum` 0.8 + `rustls`; validators shared with controller via `api::validate`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| kopia invocation    | `tokio::process::Command`, JSON streamed line-by-line; long ops in mover, short idempotent ops in controller                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| CRD/schema          | `kube::CustomResource` derive + `schemars` 1; CRDs generated by `xtask`, checked into `deploy/crds/`                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| Observability       | `kopiur-telemetry` crate: instrument once on the OTel API → Prometheus pull (`/metrics`) + optional OTLP push; all metrics `kopiur_*`; OTLP env-gated/off by default; one span per reconcile. See `docs/src/content/docs/dev/observability.md`                                                                                                                                                                                                                                                                                                                    |
| API version         | `v1alpha1` only; no conversion webhooks yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Retention           | GFS-only (`SnapshotPolicy.spec.retention`); failures bounded by flat `failedJobsHistoryLimit`; NO `successfulJobsHistoryLimit`                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| Deletion            | `Snapshot` CR owns its kopia snapshot via finalizer; `deletionPolicy: Delete`(default produced) / `Retain`(forced for discovered) / `Orphan`. Schedule-deletion cascade guarded by `SnapshotSchedule.spec.deletion.onScheduleDelete` (default `Retain`, opt-in `Delete`). Per-repo mass-deletion breaker `deletionProtection.threshold` (default 10, `0` disables, timestamp-ack release) holds bulk EXTERNAL deletes; operator prunes always bypass it. Execution is batched per repository (`snapdel-*` mover Jobs), never one Job per Snapshot — see ADR-0006. |
| Maintenance         | Default-managed: `Repository`/`ClusterRepository` `spec.maintenance` (default-on) is projected into an _owned_ `Maintenance` CR; an externally-authored `Maintenance` is always honored (never duplicated), even with `enabled: false`. ClusterRepo placement: `spec.maintenance.namespace` else `KOPIUR_NAMESPACE`.                                                                                                                                                                                                                                              |

Pinned deps: `kube` 5.0, `k8s-openapi` 0.29 (feature `v1_33`, `schemars` on),
`schemars` 1, `axum` 0.8, `croner` 3, `cel` 0.14, `ts-rs` 12. The toolchain mise
installs is **Rust 1.99.1** (`.mise/config.toml`); the workspace's published MSRV
(`rust-version`) is **1.95** — the two are different numbers and both are real,
so quote whichever one the question is about.

## Build / test / verify

Tasks live in `.mise/config.toml`; `mise tasks` lists them, `mise run <task>` runs
one. Mise is mandatory and pins the Rust toolchain plus required components.

```bash
mise run build
mise run test                  # hermetic: unit/serde/validation. No cluster, no network.
mise run clippy
mise run complexity-check      # cognitive-complexity ratchet: offender count must not grow
mise run complexity            # advisory: list every function above the threshold
mise run file-length-check     # hard gate: crates/** sources <= 500 lines, no inline test mods
mise run fmt-check
mise run gen                   # regenerate deploy/crds + RBAC (M3+)
mise run gen-check             # CI drift guard: fails if checked-in artifacts are stale

# Web console (crates/ui + crates/ui/web). The SPA is pnpm+Vite; crates/ui/build.rs
# embeds crates/ui/web/dist.
mise run ui-types              # regenerate the SPA's .ts wire types from crates/ui-model (ts-rs)
mise run ui-build              # build the SPA into crates/ui/web/dist
mise run ui-check              # SPA gate: tsc + eslint + vitest, then fail if ui-types is uncommitted
mise run image-ui              # build the console image (builds the SPA in-image)

# Cluster-dependent integration tests are #[ignore] + feature-gated, ephemeral kind only:
mise run test-int              # wraps scripts/with-kind.sh
mise run //crates/e2e:test     # full e2e: Helm-deployed operator in kind (crates/e2e/mise.toml)
# The console is NOT installed by the default e2e values — opt in per run:
KOPIUR_E2E_UI=1 KOPIUR_E2E_BINS=ui mise run //crates/e2e:test
```

Integration/e2e tests must **never** target the user's real clusters. Both tiers
pin an isolated kubeconfig (`scripts/with-kind.sh`; `target/e2e/` for the e2e
harness) and use throwaway kind clusters.

## Working style here

- This is a phased build. Land one milestone, verify it (`cargo test` + `clippy`
  green), then start the next. Don't claim a milestone done without showing the
  passing test output.
- When a milestone is large and well-specified, it's fine to delegate to a
  subagent — but always independently re-run `cargo test`/`clippy` before
  trusting the result.
- Commit/push only when the user asks. Work happens on a feature branch.
