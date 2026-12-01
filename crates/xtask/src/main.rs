//! `xtask` — codegen for kopiur.
//!
//! Subcommands (dispatched on `std::env::args`, no clap):
//!   * `gen-crds [--check]`  — write `deploy/crds/*.yaml` (one per CRD + bundle)
//!   * `gen-rbac [--check]`  — write `deploy/rbac/*.yaml` (cluster + namespaced)
//!   * `gen-docs [--check]`  — write `docs/src/content/docs/field-reference.md` from the schemas
//!   * `gen-ui-types [--check]` — write `crates/ui/web/src/api/types/*.ts`
//!   * `gen-kopia-flags [--check]` — snapshot kopia's help flags into
//!     `crates/api/tests/fixtures/kopia-flags/` (needs the pinned kopia on PATH)
//!   * `gen-all  [--check]`  — all of the above (+ dashboards)
//!   * `check-wiring`        — fail if a CRD field is read by no consumer crate
//!   * `check-phases`        — fail if a phase branch is non-exhaustive (#359)
//!   * `check-file-length [--fix]` — fail if a source file grows past 500 lines
//!     or gains an inline test module (shrink-only baseline)
//!
//! `--check` generates everything in memory and compares it against the
//! checked-in files, writing nothing and exiting non-zero on any drift. This is
//! the CI guard that keeps generated artifacts honest.
//!
//! The generation logic lives in the `xtask` library crate so tests can call it
//! directly; `main.rs` is just argument dispatch.

fn usage() {
    eprintln!(
        "usage: cargo xtask <gen-crds|gen-rbac|gen-docs|gen-ui-types|gen-kopia-flags|gen-all> [--check]\n\
                cargo xtask check-wiring\n\
                cargo xtask check-phases\n\
                cargo xtask check-file-length [--fix]\n\
         \n\
         gen-crds   generate deploy/crds/*.yaml from the kopiur-api CRD types\n\
         gen-rbac   generate deploy/rbac/*.yaml (ClusterRole + Role install modes)\n\
         gen-docs   generate docs/src/content/docs/field-reference.md from the CRD schemas\n\
         gen-ui-types\n\
         \x20          generate crates/ui/web/src/api/types/*.ts from the\n\
         \x20          kopiur-ui-model wire types (ts-rs). Deletes types the\n\
         \x20          export no longer produces; never touches the SPA's\n\
         \x20          hand-maintained src/api/types.ts barrel, which lives\n\
         \x20          outside that directory.\n\
         gen-kopia-flags\n\
         \x20          snapshot the flags `kopia help <cmd>` lists for every command\n\
         \x20          Kopiur invokes into crates/api/tests/fixtures/kopia-flags/\n\
         \x20          (runs the kopia on PATH, or KOPIA_BIN; use `mise run gen`)\n\
         gen-all    run gen-crds, gen-rbac, dashboards, gen-docs, gen-ui-types\n\
         \x20          and gen-kopia-flags\n\
         \n\
         check-wiring\n\
         \x20          fail if a CRD field is defined and schema-generated but read\n\
         \x20          by no consumer crate (an INERT field: users can set it and\n\
         \x20          nothing happens). Exemptions live in\n\
         \x20          crates/xtask/wiring-allowlist.yaml, each with a reason.\n\
         \x20          Takes no --check: it never writes anything.\n\
         \n\
         check-phases\n\
         \x20          fail if a phase branch opts out of the exhaustive-match\n\
         \x20          guarantee without the compiler saying so: a `matches!`,\n\
         \x20          a `_ =>` / `Some(_) =>` arm, an `==`/`!=` or an `if let`\n\
         \x20          against one phase variant, or a gate condition defined\n\
         \x20          controller-side where the CLI cannot see it (#359).\n\
         \x20          Exemptions live in\n\
         \x20          crates/xtask/phase-allowlist.yaml, each with a reason.\n\
         \x20          Takes no --check: it never writes anything.\n\
         \n\
         check-file-length\n\
         \x20          fail if a git-tracked crates/**/*.{{rs,ts,tsx,css}} file is over\n\
         \x20          500 lines, or a crates/*/src file has an inline\n\
         \x20          `#[cfg(test)] mod x {{ … }}` body, unless it is listed in\n\
         \x20          crates/xtask/file-length-baseline.yaml. The baseline only\n\
         \x20          shrinks: a listed file may not grow, and a shrunk or fixed\n\
         \x20          one fails until its entry is lowered or deleted.\n\
         \x20          --fix lowers/deletes entries the tree proves; it never\n\
         \x20          raises or adds one.\n\
         \n\
         --check    compare generated output against checked-in files; write\n\
                    nothing and exit non-zero if anything differs (CI drift guard)"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match args.first() {
        Some(c) => c.as_str(),
        None => {
            usage();
            std::process::exit(2);
        }
    };
    let check = args.iter().skip(1).any(|a| a == "--check");

    match cmd {
        "gen-crds" | "gen-rbac" | "gen-docs" | "gen-ui-types" | "gen-kopia-flags" | "gen-all" => {
            match xtask::run(cmd, check) {
                Ok(code) => std::process::exit(code),
                Err(e) => {
                    eprintln!("error: {e:#}");
                    std::process::exit(1);
                }
            }
        }
        // Not artifact subcommands: no output files, so no --check mode.
        "check-wiring" => match xtask::wiring::run() {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("error: {e:#}");
                std::process::exit(1);
            }
        },
        "check-phases" => match xtask::phases::run() {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("error: {e:#}");
                std::process::exit(1);
            }
        },
        "check-file-length" => {
            let mut fix = false;
            for a in args.iter().skip(1) {
                match a.as_str() {
                    "--fix" => fix = true,
                    other => {
                        eprintln!("error: check-file-length takes only `--fix`, got '{other}'\n");
                        usage();
                        std::process::exit(2);
                    }
                }
            }
            match xtask::file_length::run(fix) {
                Ok(code) => std::process::exit(code),
                Err(e) => {
                    eprintln!("error: {e:#}");
                    std::process::exit(1);
                }
            }
        }
        "-h" | "--help" | "help" => {
            usage();
            std::process::exit(0);
        }
        other => {
            eprintln!("error: unknown subcommand '{other}'\n");
            usage();
            std::process::exit(2);
        }
    }
}
