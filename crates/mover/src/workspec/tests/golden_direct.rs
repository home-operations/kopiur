//! Work specs for direct storage keep the exact bytes they have always had: a
//! controller and a mover of different versions meet during every upgrade, and
//! the controller compares rendered Jobs.
//!
//! Each string was written by the code from before a repository could be reached
//! through a kopia server. Parsing and writing it back must not change a byte.

use super::*;
use crate::serve::ServerWorkSpec;

/// One work spec around `operation` and `repository`, as the controller writes it.
fn spec(operation: &str, repository: &str) -> String {
    format!(
        "{{\"version\":1,\"operation\":{operation},\"identity\":{{\"username\":\"mydb\",\
         \"hostname\":\"prod\",\"sourcePath\":\"/data\"}},\"repository\":{repository},\
         \"targetRef\":{{\"apiVersion\":\"kopiur.home-operations.com/v1alpha1\",\"kind\":\"Snapshot\",\
         \"name\":\"n\",\"namespace\":\"prod\"}},\"hookPlan\":{{\"pre\":[],\"post\":[]}},\
         \"options\":{{\"progressIntervalSecs\":5}},\"cache\":{{\"contentCacheSizeMb\":100}},\
         \"throttle\":{{\"uploadBytesPerSecond\":1000}}}}"
    )
}

const BACKENDS: [&str; 10] = [
    r#"{"filesystem":{"path":"/repo"}}"#,
    r#"{"s3":{"bucket":"b"}}"#,
    r#"{"s3":{"bucket":"b","endpoint":"https://s3","prefix":"p/","region":"eu","disableTls":true,"disableTlsVerification":true,"caBundlePem":"PEM","ambientCredentials":true}}"#,
    r#"{"azure":{"container":"c","storageAccount":"a","prefix":"p"}}"#,
    r#"{"gcs":{"bucket":"b","prefix":"p"}}"#,
    r#"{"b2":{"bucket":"b","prefix":"p"}}"#,
    r#"{"sftp":{"host":"h","path":"/r","port":22,"username":"u","keyfile":"/k"}}"#,
    r#"{"webDav":{"url":"https://dav"}}"#,
    r#"{"rclone":{"remotePath":"r:p","startupTimeout":"30s"}}"#,
    r#"{"gdrive":{"folderId":"f"}}"#,
];

const SNAPSHOT: &str = r#"{"snapshot":{"sourcePath":"/data","tags":{}}}"#;

fn assert_unchanged<T: serde::Serialize + serde::de::DeserializeOwned>(json: &str) {
    let parsed: T = serde_json::from_str(json).unwrap_or_else(|e| panic!("{e}: {json}"));
    assert_eq!(serde_json::to_string(&parsed).unwrap(), json);
}

#[test]
fn every_direct_backend_keeps_its_bytes() {
    for backend in BACKENDS {
        assert_unchanged::<RepositoryConnect>(backend);
        assert_unchanged::<MoverWorkSpec>(&spec(SNAPSHOT, backend));
        assert_unchanged::<ServerWorkSpec>(&format!(
            "{{\"version\":1,\"repository\":{backend},\"listenPort\":51515,\
             \"auth\":{{\"password\":{{\"username\":\"u\"}}}},\"ui\":true,\"readOnly\":false}}"
        ));
    }
}

#[test]
fn the_second_repository_of_a_direct_operation_keeps_its_bytes() {
    for backend in BACKENDS {
        for operation in [
            format!("{{\"replicate\":{{\"destination\":{backend},\"deleteExtra\":false}}}}"),
            format!(
                "{{\"snapshotReplicate\":{{\"destination\":{backend},\"destinationRepository\":\
                 {{\"kind\":\"Repository\",\"name\":\"d\",\"namespace\":\"n\",\"uid\":\"u\"}},\
                 \"sourceRepository\":{{\"kind\":\"Repository\",\"name\":\"s\",\"namespace\":\"n\"}}}}}}"
            ),
        ] {
            assert_unchanged::<MoverWorkSpec>(&spec(&operation, backend));
        }
    }
}

#[test]
fn a_seeding_bootstrap_keeps_its_bytes() {
    for backend in BACKENDS {
        for from in [
            format!("{{\"backend\":{backend}}}"),
            format!(
                "{{\"repository\":{{\"kind\":\"Repository\",\"name\":\"s\",\"connect\":{backend}}}}}"
            ),
        ] {
            let operation = format!(
                "{{\"bootstrapRepository\":{{\"autoCreate\":true,\"scanCatalog\":true,\
                 \"probeOnly\":false,\"restampPolicy\":\"anyStale\",\"seed\":{{\"from\":{from},\
                 \"sourceDescription\":\"d\"}}}}}}"
            );
            assert_unchanged::<MoverWorkSpec>(&spec(&operation, backend));
        }
    }
}
