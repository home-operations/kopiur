use super::*;

// --- #547: hook Job names fit the WorkloadWithJob `<job>-pgt-0` budget ---

#[test]
fn short_hook_job_names_are_unchanged_and_need_no_legacy_lookup() {
    assert_eq!(
        hook_job_names("db-1", HookPhase::Before, 0),
        ("db-1-prehook-0".to_string(), None)
    );
    assert_eq!(
        hook_job_names("db-1", HookPhase::After, 2),
        ("db-1-posthook-2".to_string(), None)
    );
}

#[test]
fn a_long_scheduled_snapshots_hook_job_is_capped_with_a_legacy_fallback() {
    // `<schedule>-<14 digits>`: a 40-char schedule → 55-char Snapshot → a
    // 70-char hook name, which the old 63 cap made 62-63 chars.
    let snapshot = format!("{}-20260101000000", "s".repeat(40));
    let (current, legacy) = hook_job_names(&snapshot, HookPhase::After, 0);
    assert!(current.len() + "-pgt-0".len() <= 63, "{current}");
    let full = format!("{snapshot}-posthook-0");
    assert_eq!(legacy, Some(crate::naming::capped_name(&full)));
    assert_ne!(Some(current), legacy);
}

fn run_job_hook_spec(ttl: Option<i32>) -> RunJobHook {
    serde_json::from_value(serde_json::json!({
        "jobSpec": {
            "ttlSecondsAfterFinished": ttl,
            "template": { "spec": {
                "restartPolicy": "Never",
                "containers": [{ "name": "hook", "image": "busybox" }],
            }},
        },
    }))
    .unwrap()
}

#[test]
fn a_hook_job_always_gets_a_ttl_so_it_cannot_outlive_the_run() {
    // The hook Job is owner-ref'd to the per-run Snapshot, which is retained for
    // the whole GFS window (it owns the kopia snapshot via a finalizer). Without a
    // TTL, ownerRef GC leaves the finished Job AND its Pod lying around for months
    // — one pair per hook, per backup. This was the only Job the operator built
    // without one (#240).
    let spec = hook_job_spec(&run_job_hook_spec(None));
    assert_eq!(
        spec.ttl_seconds_after_finished,
        Some(kopiur_api::common::DEFAULT_JOB_TTL_SECONDS as i32)
    );
    // An explicit value is the user's call — keeping the Job for post-mortem is a
    // legitimate choice, and 0 (reap immediately) must not be read as "unset".
    assert_eq!(
        hook_job_spec(&run_job_hook_spec(Some(0))).ttl_seconds_after_finished,
        Some(0)
    );
    assert_eq!(
        hook_job_spec(&run_job_hook_spec(Some(86_400))).ttl_seconds_after_finished,
        Some(86_400)
    );
}

fn pod(name: &str, phase: Option<&str>) -> Pod {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name },
        "status": phase.map(|p| serde_json::json!({ "phase": p })),
    }))
    .unwrap()
}

#[test]
fn pick_exec_pod_prefers_running_and_messages_are_actionable() {
    // Empty list: names the selector, the namespace, and the fix.
    let err = pick_exec_pod(&[], "app=pg", "billing").unwrap_err();
    assert!(err.contains("app=pg"), "{err}");
    assert!(err.contains("billing"), "{err}");
    assert!(err.contains("scale the workload up or"), "{err}");

    // A Running pod is selected over a Pending one.
    let pods = vec![
        pod("pending", Some("Pending")),
        pod("running", Some("Running")),
    ];
    assert_eq!(
        pick_exec_pod(&pods, "app=pg", "billing")
            .unwrap()
            .name_any(),
        "running"
    );

    // Matches but none Running: a distinct, actionable message.
    let pods = vec![pod("pending", Some("Pending"))];
    let err = pick_exec_pod(&pods, "app=pg", "billing").unwrap_err();
    assert!(err.contains("none Running"), "{err}");
}

#[test]
fn hook_timeout_parses_or_defaults() {
    assert_eq!(hook_timeout(Some("2m")), Duration::from_secs(120));
    assert_eq!(hook_timeout(None), DEFAULT_HOOK_TIMEOUT);
    // Unparseable falls back to the default (the webhook rejects it at
    // admission; this is the defensive path).
    assert_eq!(hook_timeout(Some("soon")), DEFAULT_HOOK_TIMEOUT);
}

#[test]
fn phase_strings_cover_both_lists() {
    assert_eq!(HookPhase::Before.list_name(), "beforeSnapshot");
    assert_eq!(HookPhase::After.list_name(), "afterSnapshot");
    assert_eq!(HookPhase::Before.failed_reason(), "PreHookFailed");
    assert_eq!(HookPhase::After.failed_reason(), "PostHookFailed");
}

#[test]
fn hook_failure_condition_message_names_hook_and_both_fixes() {
    let f = HookFailure {
        index: 1,
        kind: "WorkloadExec",
        message: "command [\"pg_backup_start\"] in pod `pg-0` failed: non-zero exit".into(),
    };
    let msg = f.condition_message(HookPhase::Before, "postgres-data");
    assert!(
        msg.contains("beforeSnapshot hook #1 (WorkloadExec)"),
        "{msg}"
    );
    assert!(msg.contains("postgres-data"), "{msg}");
    assert!(msg.contains("continueOnFailure: true"), "{msg}");
}

#[tokio::test]
async fn http_hook_rejects_bad_url_and_method_with_actionable_messages() {
    let bad_url = HttpRequestHook {
        url: "not a url".into(),
        method: None,
        body: None,
        headers: Vec::new(),
        timeout: None,
        continue_on_failure: false,
    };
    let err = run_http_hook(&bad_url).await.unwrap_err();
    assert!(err.contains("not a valid URL"), "{err}");

    let bad_method = HttpRequestHook {
        url: "http://example.invalid/notify".into(),
        method: Some("FETCH IT".into()),
        body: None,
        headers: Vec::new(),
        timeout: None,
        continue_on_failure: false,
    };
    let err = run_http_hook(&bad_method).await.unwrap_err();
    assert!(err.contains("not a valid HTTP method"), "{err}");
}

#[tokio::test]
async fn http_hook_rejects_bad_headers_with_actionable_messages() {
    let hook = HttpRequestHook {
        url: "https://example/notify".into(),
        method: None,
        body: None,
        headers: vec![kopiur_api::snapshot_policy::HttpHeader {
            name: "Bad Header".into(),
            value: "x".into(),
        }],
        timeout: None,
        continue_on_failure: false,
    };
    let err = run_http_hook(&hook).await.unwrap_err();
    assert!(
        err.contains("Bad Header"),
        "message names the offending header: {err}"
    );

    let hook = HttpRequestHook {
        url: "https://example/notify".into(),
        method: None,
        body: None,
        headers: vec![kopiur_api::snapshot_policy::HttpHeader {
            name: "X-Api-Key".into(),
            value: "bad\nvalue".into(),
        }],
        timeout: None,
        continue_on_failure: false,
    };
    let err = run_http_hook(&hook).await.unwrap_err();
    assert!(
        err.contains("X-Api-Key"),
        "message names the offending header: {err}"
    );
}
