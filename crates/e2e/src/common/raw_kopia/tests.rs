use super::*;

#[test]
fn json_array_skips_what_kopia_prints_around_it() {
    let out = "NOTICE: something\n[\n {\"id\":\"a\"},\n {\"id\":\"b\"}\n]\ntrailing line\n";
    let ids = manifest_ids(&json_array(out));
    assert_eq!(ids.into_iter().collect::<Vec<_>>(), ["a", "b"]);
    assert!(json_array("[\n]").is_empty());
}

#[test]
#[should_panic(expected = "no JSON array")]
fn output_without_an_array_is_not_an_empty_listing() {
    json_array("ERROR open repository: repository is not connected\n");
}
