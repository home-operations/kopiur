use super::*;
use tokio::io::AsyncWriteExt as _;

struct Test;

impl Overrun for Test {
    fn error(limit: u64) -> io::Error {
        io::Error::other(format!("test-overrun at {limit}"))
    }
}

#[tokio::test]
async fn limited_sink_refuses_write_past_limit_and_counts_accepted() {
    let mut sink: LimitedSink<Vec<u8>, Test> = LimitedSink::limited(Vec::new(), 4);
    let progress = sink.progress();

    sink.write_all(b"abcd").await.expect("exactly the limit");
    assert_eq!(sink.written(), 4);
    assert_eq!(
        progress.load(Ordering::Relaxed),
        4,
        "the handle sees the count"
    );
    assert!(!sink.refused());

    let error = sink.write_all(b"e").await.expect_err("limit + 1");
    assert!(sink.refused());
    assert_eq!(
        error.to_string(),
        "test-overrun at 4",
        "the policy's wording"
    );
    assert_eq!(sink.written(), 4, "a refused write is not counted");
    assert_eq!(sink.into_inner(), b"abcd");
}
