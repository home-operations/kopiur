use super::restore_request::restore_target_from_args;
use super::*;

use kopiur_api::common::ObjectRef;
use kopiur_api::restore::{PathSelection, PvcTemplate};
use kopiur_api::{PopulatorTarget, RestoreSource, RestoreTarget};
use kopiur_ops::actions::restore::RestoreRequest;
use kopiur_ops::actions::snapshot::SnapshotNowRequest;

use clap::Parser;

fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(std::iter::once("kubectl-kopiur").chain(args.iter().copied()))
}

mod parsing;
mod request_conversion;
