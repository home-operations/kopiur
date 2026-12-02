---
title: "kopiur-api conventions (READ BEFORE EDITING `crates/api`)"
sidebar:
  label: API conventions
---

These conventions are load-bearing — they were derived empirically against `kube 3.1` + `k8s-openapi 0.27` + `schemars 1.2` on Rust 1.95 (and re-verified against `kube 4.0` + `k8s-openapi 0.28` and `kube 5.0` + `k8s-openapi 0.29`, which generate byte-identical CRDs). Violating them breaks either CRD schema generation or compilation. ADR-0003 is the source of truth for _what_ the fields are; this file is _how_ to encode them in Rust.

## 1. CRD top-level types

```rust
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "kopiur.home-operations.com",
    version = "v1alpha1",
    kind = "SnapshotPolicy",
    namespaced,                       // OMIT this line for ClusterRepository (cluster-scoped)
    status = "SnapshotPolicyStatus",
    shortname = "kopiasp",
    category = "kopiur",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotPolicySpec { ... }
```

- The `kind` derive generates the root struct named by `kind` (e.g. `SnapshotPolicy`), with your `*Spec` as `.spec` and `*Status` as `.status`. Re-export both from `lib.rs`.
- Every spec/sub-object/status struct: `#[serde(rename_all = "camelCase")]`.

## 2. Discriminated unions = **externally-tagged** Rust enums

Do **NOT** use `#[serde(tag = "...")]` (internally tagged). kube's structural-schema rewriter hoists `oneOf` branch properties to the root and panics if a shared property (the tag) differs across branches. Use serde's default external tagging:

```rust
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Backend { S3(S3Backend), Filesystem(FilesystemBackend), ... }
```

Wire shape: `backend: { s3: {...} }` (this matches ADR-0001 §3.1's YAML). The enum still gives compile-time "exactly one variant" + exhaustive `match` — the ADR §5.5 thesis is fully preserved. Provide a `kind_str(&self) -> &'static str` helper for status/metrics/printcolumns. Webhook validates per-variant _content_.

This applies to: `Backend`, `AllowedNamespaces`, `RestoreSource`, `RestoreTarget`, `Hook`, and any other "exactly one of" surface.

Simple closed string enums (no payload) are fine as plain unit enums and serialize as strings: `DeletionPolicy{Delete,Retain,Orphan}`, `Origin`, `*Phase`, `RepositoryKind`, `ConcurrencyPolicy`, etc. Give them `#[derive(... Copy, Eq, Default ...)]` and mark the default variant `#[default]`.

## 3. `Eq` and k8s-openapi types

`k8s-openapi` types (`LabelSelector`, `ResourceRequirements`, `SecurityContext`, `PodSpec`, `JobSpec`, `Condition`, …) implement `PartialEq` but **not** `Eq`. Any struct embedding one (directly or transitively) must derive `PartialEq` only — never `Eq`. Reuse these types from k8s-openapi; do not re-invent them. The `schemars` feature is enabled on k8s-openapi workspace-wide so they derive `JsonSchema`.

Use `k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, Condition}` and `k8s_openapi::api::core::v1::{ResourceRequirements, SecurityContext, ...}`.

## 4. Optional blocks & forward-compat (ADR §4.11)

Every credential/policy/identity/schedule surface is a **sub-object**, not a leaf field. Optionals: `#[serde(default, skip_serializing_if = "Option::is_none")] pub x: Option<T>`. Bools that default false: `#[serde(default, skip_serializing_if = "std::ops::Not::not")]`. Vecs: `#[serde(default, skip_serializing_if = "Vec::is_empty")]`.

Exception: `manualRun.completedAt` (`ReplicationManualRunStatus` and `maintenance::ManualRunStatus`) deliberately omits `skip_serializing_if` — a non-terminal-phase status patch must emit an explicit JSON `null` so the RFC-7386 merge-patch clears a stale timestamp left standing from a prior run; see the field comments and #394.

## 4a. Schema defaults (`#[schemars(default = …)]`)

A schemars `default` becomes a CRD `default:` that the **API server materializes
server-side** (absent → present at admission), and it is what `kubectl explain`,
the YAML language server, and the generated [field reference](/field-reference/)
show. schemars 1 does **not** pick up a `#[serde(default = "fn")]` on its own — pair
it with `#[schemars(default = "fn")]`, and for an `Option<T>` field the fn must
return the field's `Option` type (a bare `T` fails the `JsonSchema` derive):

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
#[schemars(default = "default_failed_jobs_history_limit")]
pub failed_jobs_history_limit: Option<u32>,
// ...
fn default_failed_jobs_history_limit() -> Option<u32> { Some(DEFAULT_FAILED_JOBS_HISTORY_LIMIT) }
```

**Only emit a schema default where it is context-free** — where the controller
resolves an absent field to _exactly_ that constant (an `unwrap_or(CONST)` shape),
and the field's meaning does not depend on where it sits. Materializing the value
must be behavior-preserving. Do **NOT** emit one for a field whose effective
default is context-dependent (origin/source/kind/webhook-resolved, or the lower
link of an inheritance chain) — those stay `—` in the reference and state their
resolution rule in the doc comment instead. Guard each added default with a test
that walks `T::crd()` and asserts the schema `default` equals the constant (see
`repository::tests::repository_schema_emits_context_free_defaults`); duration-string
defaults additionally assert `parse("30m") == DEFAULT_…`.

## 4b. Docs are generated — edit the doc comment, then `mise run gen`

`docs/src/content/docs/field-reference.md` is generated from the CRD schemas by `cargo xtask
gen-docs` (folded into `mise run gen`) and drift-gated by `mise run gen-check`.
The **field descriptions come from the Rust doc comments** in `crates/api`, so any
`///` edit that changes a field's meaning, type, or default must be followed by
`mise run gen` — otherwise `gen-check` fails in CI. Never hand-edit
`field-reference.md`. Doc comments render as Markdown (rustdoc intra-doc links like
``[`X`]`` are stripped to `` `X` `` by the generator), so write them to read
well in both `cargo doc` and the reference page.

## 4c. kopia flags — every one is classified (`crates/api/src/kopia_flags/`)

Every flag kopia's help lists for a command Kopiur invokes carries a reviewed
`FlagDisposition` (`Modeled { spec_path }`, `OwnedByKopiur`, `Global`,
`Rejected { use_instead }`, `Unmodeled`) in `crates/api/src/kopia_flags/table/` (one
file per command family; shared constructors and reasons in `table.rs`).
There is no "unreviewed" variant. The same table drives admission of the
escape hatches (`spec.kopiaArgs.*`, legacy `spec.extraArgs`).

- **Kopia help snapshots** live in `crates/api/tests/fixtures/kopia-flags/`,
  written by `cargo xtask gen-kopia-flags` (part of `mise run gen`), which runs the
  mise-pinned `kopia help <command>`. Each file records the kopia version, so a
  kopia bump without regeneration fails `mise run gen-check` (CI's Rust Lint job
  installs the pinned kopia through mise). The hermetic test suite never needs kopia.
- **Ratchet** (`crates/api/tests/kopia_flag_coverage.rs`): fails when a snapshot
  flag has no table entry, when an entry names a flag kopia dropped, or when a
  `Modeled`/`use_instead` path is not in `deploy/crds/`. After a kopia bump:
  `mise run gen`, then classify whatever the test names.
- **Round trip** (`crates/mover/tests/kopia_flag_roundtrip.rs`): every `Modeled`
  row of `snapshot create` and `policy set` needs a sample proving the field puts
  the flag on the command line and removing it takes it off (absent flag, or the
  path-scope `policy delete` / identity-scope `inherit`).
- **Adding a command**: add a `KopiaCommand` variant; the exhaustive
  `flag_tables` match then demands its table, and `gen-kopia-flags` snapshots it.
- **Hidden flags** (`.Hidden()` in kopia) never appear in help, even under
  `--help-full`. The ones Kopiur passes are listed in `HIDDEN_FLAGS_USED`; the
  real-kopia integration tests are their guard.

## 5. Status

Always carries `resolved.*` pinned values (ADR §4.2: resolved identity pinned at admission, never re-rendered). `conditions: Vec<Condition>` using the k8s-openapi type. Phase is a closed enum with a `#[default]` of `Pending`.

## 6. Tests (in each CRD module or `tests/`)

Use the YAML→JSON→typed bridge (the API-server path), never YAML straight into a typed value (a YAML library's enum handling is not the wire format):

```rust
fn from_yaml<T: serde::de::DeserializeOwned>(yaml: &str) -> T {
    let v: serde_json::Value = serde_saphyr::from_str(yaml).unwrap();
    serde_json::from_value(v).unwrap()
}
```

Per CRD, test: (a) `T::crd()` group/kind/scope/version; (b) round-trip the exact ADR YAML and assert key fields + structural `spec == reparse(serialize(spec))`; (c) each union variant (de)serializes under its expected key; (d) unknown variant is rejected.

Run: `cargo test -p kopiur-api`. Schema generation is exercised by any `T::crd()` call — if an enum is mis-encoded, that call panics, so the `crd()` test catches it.

## 7. File length and the two ratchets (workspace-wide)

This rule applies to every crate, not only `crates/api`.

**The cap.** Every git-tracked, hand-written `crates/**/*.{rs,ts,tsx,css}` file is
at most **500 lines** as `wc -l` counts them, measured after `cargo fmt` / the SPA
formatter. Generated output is exempt: the ts-rs types under
`crates/ui/web/src/api/types/`, `*.gen.ts`, and `*.snap`. Comments and blank lines
count — they cost the reader the same scroll — so a file is never brought under
the cap by deleting documentation.

**Tests live in their own files.** A production file under `crates/*/src/` never
carries an inline `#[cfg(test)] mod x { … }` body. Declare `#[cfg(test)] mod tests;`
and put the body in `x/tests.rs`; when that file outgrows the cap too, make it a
directory, `x/tests/mod.rs` plus one `x/tests/<topic>.rs` per topic.

**How to split a file that is over.**

1. Split by responsibility: one submodule per concern (say `plan/`, `apply/`,
   `status/`), each with a doc comment saying what it owns. Turn `foo.rs` into
   `foo.rs` (or `foo/mod.rs`) plus `foo/<concern>.rs`.
2. Keep public paths stable. In `kopiur-api`, a moved `pub` item keeps its old
   path through a `pub use` re-export, because downstream tools import it.
3. Do not chunk mechanically. `include!`, `#[path = …]` and `part1.rs`/`part2.rs`
   files are not splits; they hide one long file behind several names.
4. Update anything that cites the old path: `crates/xtask/phase-allowlist.yaml`,
   `crates/xtask/wiring-allowlist.yaml`, tests that read source files, and docs
   that name `file.rs`.

**The ratchets.** Both run in CI:

| Gate                         | What it fails on                                                                                                                                                            | Allowlist                                                                                                           |
| ---------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| `mise run file-length-check` | Any in-scope file over 500 lines, or any inline test-module body (`cargo xtask check-file-length`, `crates/xtask/src/file_length.rs`).                                      | None. The cap is hard: the original shrink-only baseline drained to empty and was deleted.                          |
| `mise run complexity-check`  | The number of functions above the cognitive-complexity threshold (`clippy.toml`, 25) grows past `BUDGET` in `.mise/config.toml`. `mise run complexity` lists the offenders. | A count budget. It only goes down: after you bring a function under the threshold, lower `BUDGET` to the new count. |

When either gate fails, fix the code: split the file, or pull pure, unit-testable
helpers out of the complex function. Never raise the budget or add an exemption.
