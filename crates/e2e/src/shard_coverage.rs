use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    // CARGO_MANIFEST_DIR is <root>/crates/e2e.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root resolves")
}

/// Every `--test` target: `crates/e2e/tests/*.rs`.
fn test_binaries() -> BTreeSet<String> {
    binaries_in(&repo_root().join("crates/e2e/tests"))
}

/// The integration-test binaries cargo auto-discovers in `dir`, by target name:
/// each `<name>.rs`, and each `<name>/main.rs` (a binary split into topic
/// modules keeps its name). A directory WITHOUT a `main.rs`, like `common/`, is a
/// shared module, not a binary.
fn binaries_in(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let is_binary = if path.is_dir() {
                path.join("main.rs").is_file()
            } else {
                path.extension()? == "rs"
            };
            is_binary
                .then(|| path.file_stem()?.to_str().map(str::to_string))
                .flatten()
        })
        .collect()
}

#[test]
fn binary_discovery_follows_cargos_test_target_rules() {
    let dir = std::env::temp_dir().join(format!("kopiur-e2e-binaries-in-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (file, body) in [
        ("flat.rs", ""),
        ("split/main.rs", ""),
        ("split/topic.rs", ""),
        ("common/mod.rs", ""),
        ("notes.txt", ""),
    ] {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().expect("has parent")).expect("mkdir");
        std::fs::write(&path, body).expect("write fixture");
    }
    let found = binaries_in(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        found,
        BTreeSet::from(["flat".to_string(), "split".to_string()]),
        "`<name>.rs` and `<name>/main.rs` are binaries; `common/mod.rs` and \
         non-Rust files are not"
    );
}

/// Every binary named in a `bins: "..."` value in the e2e job's matrix.
/// The values are single-line and double-quoted, so this needs no YAML parser.
fn sharded_binaries() -> BTreeSet<String> {
    let path = repo_root().join(".github/workflows/ci.yaml");
    let yaml =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    yaml.lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("bins:")?.trim();
            let inner = rest.strip_prefix('"')?.strip_suffix('"')?;
            Some(inner.split_whitespace().map(str::to_string))
        })
        .flatten()
        .collect()
}

#[test]
fn every_e2e_test_binary_runs_in_some_ci_shard() {
    let binaries = test_binaries();
    assert!(
        binaries.len() > 10,
        "sanity: expected to discover many test binaries, found {binaries:?}"
    );
    let sharded = sharded_binaries();

    let orphans: Vec<_> = binaries.difference(&sharded).cloned().collect();
    assert!(
        orphans.is_empty(),
        "these e2e test binaries are in NO shard's `bins:`, so CI never runs them \
             — they are dead code and cannot catch a regression: {orphans:?}\n\
             Fix: add each to a `matrix.include` entry's `bins:` in the e2e job \
             in .github/workflows/ci.yaml. Set `backends: true` if the binary uses \
             Need::Minio/WorkloadNs/ProjectionNs (WorkloadNs and ProjectionNs imply \
             Minio), and `csi: true` if it needs VolumeSnapshots. Give it its own \
             shard if it restarts or reshapes the operator."
    );

    // The reverse direction: a `bins:` entry naming a binary that no longer
    // exists makes `cargo test --test <name>` fail the whole shard.
    let phantom: Vec<_> = sharded.difference(&binaries).cloned().collect();
    assert!(
        phantom.is_empty(),
        "these names appear in a shard's `bins:` but have no \
             crates/e2e/tests/<name>.rs or <name>/main.rs — `cargo test --test <name>` will fail the \
             shard: {phantom:?}"
    );
}

/// One `matrix.include` entry of the e2e job: its `bins:` value and its
/// `partition:` value, when it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Shard {
    name: String,
    bins: String,
    partition: Option<String>,
}

/// The value of a `key: "..."` or `key: ...` line, without quotes.
fn scalar<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.trim().strip_prefix(key)?.trim();
    Some(rest.trim_matches('"'))
}

/// Every `- shard:` entry of the e2e job's matrix, read off the file's own
/// line shape (each key is on a line of its own), so this needs no YAML
/// parser.
fn shards() -> Vec<Shard> {
    let path = repo_root().join(".github/workflows/ci.yaml");
    let yaml =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let mut shards: Vec<Shard> = Vec::new();
    for line in yaml.lines() {
        if let Some(name) = scalar(line, "- shard:") {
            shards.push(Shard {
                name: name.to_string(),
                bins: String::new(),
                partition: None,
            });
        } else if let (Some(bins), Some(shard)) = (scalar(line, "bins:"), shards.last_mut()) {
            shard.bins = bins.to_string();
        } else if let (Some(partition), Some(shard)) =
            (scalar(line, "partition:"), shards.last_mut())
        {
            shard.partition = Some(partition.to_string());
        }
    }
    shards
}

/// What is wrong with the way `shards` (all with the same `bins:`) cover
/// their tests, if anything. Pure.
///
/// One unpartitioned entry runs every test. A partitioned set must be
/// exactly `slice:1/N` through `slice:N/N`: nextest gives each test to one
/// slice, so a missing slice is a set of tests that never runs, a slice
/// listed twice runs its tests twice, and two sets with different `N` (or
/// a partitioned entry beside an unpartitioned one) overlap.
fn partition_problem(shards: &[&Shard]) -> Option<String> {
    let partitions: Vec<&str> = shards
        .iter()
        .filter_map(|s| s.partition.as_deref())
        .collect();
    if partitions.is_empty() {
        return (shards.len() > 1).then(|| "more than one unpartitioned shard".to_string());
    }
    if partitions.len() != shards.len() {
        return Some("a partitioned shard beside an unpartitioned one".to_string());
    }
    let n = partitions.len();
    let mut expected: Vec<String> = (1..=n).map(|m| format!("slice:{m}/{n}")).collect();
    let mut found: Vec<String> = partitions.iter().map(|p| p.to_string()).collect();
    expected.sort();
    found.sort();
    (found != expected).then(|| format!("expected {expected:?}, found {found:?}"))
}

/// A shard that takes too long is split with `partition: "slice:M/N"` into
/// N jobs. The split is only complete when every one of the N slices has a
/// job. A slice that is left out, or dropped later when someone removes a
/// "redundant" entry, is silent: CI stays green and those tests never run.
#[test]
fn every_partitioned_shard_lists_all_of_its_slices() {
    let shards = shards();
    assert!(
        shards.len() > 10 && shards.iter().all(|s| !s.bins.is_empty()),
        "sanity: expected to read the e2e matrix, found {shards:?}"
    );
    let mut by_bins: std::collections::BTreeMap<&str, Vec<&Shard>> = Default::default();
    for shard in &shards {
        by_bins.entry(shard.bins.as_str()).or_default().push(shard);
    }
    for (bins, group) in &by_bins {
        let names: Vec<&str> = group.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            partition_problem(group),
            None,
            "the shards {names:?} (bins: \"{bins}\") do not cover their tests exactly \
                 once. Fix: in .github/workflows/ci.yaml give them `partition: \"slice:1/N\"` \
                 through `\"slice:N/N\"`, one entry each, or one entry with no `partition`."
        );
    }
    // A binary named by two different `bins:` values runs twice, or, with
    // partitions, is sliced two different ways.
    let mut owner: std::collections::BTreeMap<&str, &str> = Default::default();
    for bins in by_bins.keys() {
        for binary in bins.split_whitespace() {
            if let Some(other) = owner.insert(binary, bins) {
                panic!(
                    "the e2e binary `{binary}` is in two different `bins:` values \
                         (\"{other}\" and \"{bins}\"), so CI runs it twice"
                );
            }
        }
    }
}

#[test]
fn a_partition_set_must_be_complete_and_not_overlap() {
    let shard = |partition: Option<&str>| Shard {
        name: "s".into(),
        bins: "b".into(),
        partition: partition.map(str::to_string),
    };
    let check = |partitions: &[Option<&str>]| {
        let shards: Vec<Shard> = partitions.iter().map(|p| shard(*p)).collect();
        partition_problem(&shards.iter().collect::<Vec<_>>())
    };
    assert_eq!(check(&[None]), None);
    assert_eq!(
        check(&[Some("slice:1/3"), Some("slice:3/3"), Some("slice:2/3")]),
        None
    );
    // A slice left out, a slice listed twice, and the wrong total.
    assert!(check(&[Some("slice:1/3"), Some("slice:2/3")]).is_some());
    assert!(check(&[Some("slice:1/2"), Some("slice:1/2")]).is_some());
    assert!(check(&[Some("slice:1/2"), Some("slice:2/3")]).is_some());
    // Every test twice, and a partitioned entry beside an unpartitioned one.
    assert!(check(&[None, None]).is_some());
    assert!(check(&[None, Some("slice:1/1")]).is_some());
}
