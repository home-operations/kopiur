use super::*;

const HELP: &str = "\
usage: kopia snapshot restore [<flags>] <sources>...

Restore a directory.

--no-overwrite-files --no-overwrite-directories

Flags:
      --[no-]help                Show context-sensitive help (also try
                                 --help-long and --help-man).
  -p, --password=PASSWORD        Repository password.
      --description=DESCRIPTIONFree-form snapshot description.
      --parallel=8               Restore parallelism
  -a, --[no-]all                 All

Args:
  <sources>  --not-a-flag
";

#[test]
fn parses_only_the_flag_column_of_the_flags_section() {
    let set = parse_flags(HELP);
    let lines: Vec<&str> = set.values().map(String::as_str).collect();
    assert_eq!(
        lines,
        vec![
            "-a, --[no-]all",
            "--description=V",
            "--[no-]help",
            "--parallel=V",
            "-p, --password=V",
        ]
    );
}
