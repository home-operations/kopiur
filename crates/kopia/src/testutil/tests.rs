use super::*;

#[test]
fn writes_an_executable_with_exact_contents() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shim.sh");
    let body = "#!/bin/sh\necho \"$@\"\n";
    write_executable(&path, body);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
    let out = Command::new(&path).arg("hi").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hi\n");
}
