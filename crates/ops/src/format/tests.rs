use super::*;

#[test]
fn human_bytes_uses_binary_units() {
    assert_eq!(human_bytes(0), "0 B");
    assert_eq!(human_bytes(512), "512 B");
    // The last value that stays in bytes: 1024 is the first KiB.
    assert_eq!(human_bytes(1023), "1023 B");
    assert_eq!(human_bytes(1536), "1.5 KiB");
    assert_eq!(human_bytes(3 * 1024 * 1024), "3.0 MiB");
    assert_eq!(human_bytes(2 * 1024 * 1024 * 1024), "2.0 GiB");
    assert_eq!(human_bytes(5_368_709_120), "5.0 GiB");
}

#[test]
fn empty_cell_is_the_single_placeholder() {
    assert_eq!(EMPTY_CELL, "-");
}
