use super::*;
use clap::Parser;

fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(std::iter::once("kubectl-kopiur").chain(args.iter().copied()))
}

mod parsing;
mod request_conversion;
