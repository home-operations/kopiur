use super::*;

#[test]
fn flag_bool_table() {
    for t in ["true", "T", "yes", "Y", "on", "ON", "1", "True"] {
        assert_eq!(flag_bool::<false>(t), Ok(true), "{t}");
    }
    for f in ["false", "F", "no", "N", "off", "OFF", "0", "False"] {
        assert_eq!(flag_bool::<true>(f), Ok(false), "{f}");
    }
}

#[test]
fn flag_bool_empty_is_the_default() {
    assert_eq!(flag_bool::<true>(""), Ok(true));
    assert_eq!(flag_bool::<false>(""), Ok(false));
}

#[test]
fn flag_bool_garbage_is_an_actionable_error() {
    let err = flag_bool::<false>("maybe").expect_err("garbage is refused");
    assert_eq!(
        err,
        "'maybe' is not a valid boolean; use true/false (also accepted: 1/0, yes/no, on/off); \
         unset it or leave it empty for the default"
    );
}
