//! Shared helpers for the e2e scenarios — the code lives in the library as
//! [`kopiur_e2e::common`]; this module only re-exports it so a single-file
//! binary keeps saying `mod common;` / `use common::{...}`. A binary split into
//! `tests/<bin>/main.rs` + topic modules says `use kopiur_e2e::common;` instead
//! (`mod common;` there would resolve to `tests/<bin>/common.rs`). As a
//! subdirectory module cargo does NOT compile this as its own test binary.

#![allow(unused_imports)]

pub use kopiur_e2e::common::*;
