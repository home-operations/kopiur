//! Finding the one workload pod to exec into, and the exec plumbing around it:
//! the timeout-free kube client, the attach parameters, and the stdin-holding
//! consumer wrapper.

use k8s_openapi::api::core::v1::Pod;
use kopiur_api::secctx_compat::pod_is_running;
use kube::api::{AttachParams, ListParams};
use kube::{Api, ResourceExt};

use super::{EXEC_STDERR_BUF, EXEC_STREAM_BUF};
use crate::error::{MoverError, Result};

/// Pick the one pod a stream source may exec into.
///
/// Requires EXACTLY ONE `Running`, non-terminating match. Zero, several, or
/// only-not-running are each a distinct named failure rather than an arbitrary
/// pick: a backup that silently dumped a different replica than the operator
/// intended is worse than a backup that stops and says why.
///
/// Pure over the listed pods so every message is unit-testable without a cluster.
pub fn pick_stream_pod<'a>(
    pods: &'a [Pod],
    selector: &str,
    namespace: &str,
) -> std::result::Result<&'a Pod, String> {
    if pods.is_empty() {
        return Err(format!(
            "no pod matches podSelector `{selector}` in namespace `{namespace}`. Fix: scale the \
             workload up, or fix the selector"
        ));
    }
    let live: Vec<&Pod> = pods
        .iter()
        .filter(|p| pod_is_running(p) && p.metadata.deletion_timestamp.is_none())
        .collect();
    match live.as_slice() {
        [] => Err(format!(
            "podSelector `{selector}` matched {} pod(s) in namespace `{namespace}`, but none is \
             Running and not terminating. Fix: wait for the workload to become ready, or fix the \
             selector",
            pods.len()
        )),
        [one] => Ok(one),
        many => Err(format!(
            "podSelector `{selector}` matched {} running pods in namespace `{namespace}` ({}), \
             but a stream source needs exactly one, not an arbitrary replica. Fix: narrow the \
             selector (e.g. add a role/primary label)",
            many.len(),
            many.iter()
                .map(|p| p.name_any())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The kube client the stream paths exec through.
///
/// NOT [`kube::Client::try_default`]. That infers a [`kube::Config`] carrying
/// kube's 295 s `write_timeout` default, which `hyper_timeout::TimeoutConnector`
/// applies as a PER-WRITE timeout on the connection — so a single stalled write
/// tears the connection down. On a `streamExec` restore WE are the writer
/// (`kopia show` piped into the consumer's stdin), and a `psql` applying one
/// enormous statement legitimately backpressures for longer than that. The
/// restore would then fail with a transport error and the message would blame the
/// user's command for a timeout kopiur imposed on itself.
///
/// `read_timeout` is already `None` in kube (4.x and 5.x) precisely so exec/attach sessions
/// survive; `write_timeout` was left at its default. Both are cleared here, and
/// `connect_timeout` is deliberately KEPT — a connection that cannot be
/// established should fail fast.
///
/// The exec's status channel rides the same [`kube::api::AttachedProcess`], so one
/// client covers the transfer and the verdict; there is no second, differently
/// configured client that could time out where the first did not.
pub async fn exec_client() -> Result<kube::Client> {
    let mut config = kube::Config::infer()
        .await
        .map_err(|e| MoverError::KubeClient {
            source: Box::new(kube::Error::InferConfig(e)),
        })?;
    clear_exec_timeouts(&mut config);
    kube::Client::try_from(config).map_err(|e| MoverError::KubeClient {
        source: Box::new(e),
    })
}

/// Strip the per-request timeouts an exec/attach session must not carry.
///
/// Split out of [`exec_client`] so it is unit-testable: `Config::infer` needs a
/// kubeconfig or in-cluster environment, so the only hermetic way to prove the
/// 295 s `write_timeout` is really gone is to test the transformation itself.
/// Without that proof the guarantee rests on two assignments that a later edit
/// could drop silently — and the symptom would be a large `streamExec` restore
/// failing partway through with a transport error that blames the user's command.
///
/// `connect_timeout` is deliberately LEFT ALONE: a connection that cannot be
/// established should fail fast.
pub(super) fn clear_exec_timeouts(config: &mut kube::Config) {
    config.write_timeout = None;
    config.read_timeout = None;
}

/// Resolve the single workload pod for `selector` in `namespace`.
pub async fn resolve_pod(client: &kube::Client, namespace: &str, selector: &str) -> Result<Pod> {
    let api: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let listed = api
        .list(&ListParams::default().labels(selector))
        .await
        .map_err(|e| MoverError::StreamPodResolve {
            detail: format!("listing pods with selector `{selector}` in `{namespace}` failed: {e}"),
        })?;
    pick_stream_pod(&listed.items, selector, namespace)
        .cloned()
        .map_err(|detail| MoverError::StreamPodResolve { detail })
}

/// [`AttachParams`] for a producer exec: read stdout and stderr, no stdin, with
/// buffers sized for bulk transfer rather than kube-rs's 1 KiB default.
pub fn producer_attach_params(container: Option<&str>) -> AttachParams {
    let mut p = AttachParams::default()
        .stdin(false)
        .stdout(true)
        .stderr(true)
        .max_stdout_buf_size(EXEC_STREAM_BUF)
        .max_stderr_buf_size(EXEC_STDERR_BUF);
    if let Some(c) = container {
        p = p.container(c.to_string());
    }
    p
}

/// [`AttachParams`] for a consumer exec: write stdin, read stderr only.
///
/// `stdout(false)` is deliberate. The restore target is something like `psql`, whose
/// stdout is chatter we have no use for — and not requesting it means kube-rs never
/// even opens that channel, so there is no path by which restored data could be
/// echoed back into our process.
pub fn consumer_attach_params(container: Option<&str>) -> AttachParams {
    let mut p = AttachParams::default()
        .stdin(true)
        .stdout(false)
        .stderr(true)
        .max_stdin_buf_size(EXEC_STREAM_BUF)
        .max_stderr_buf_size(EXEC_STDERR_BUF);
    if let Some(c) = container {
        p = p.container(c.to_string());
    }
    p
}

/// `$0` for the wrapper shell. Shows up in the target's process list, so it names
/// itself rather than appearing as a mystery `sh`.
pub const STREAM_WRAPPER_ARGV0: &str = "kopiur-stream-consumer";

/// The consumer's argv, wrapped so a shell stays alive holding stdin open.
///
/// **This is a data-integrity fix, not a style choice.** Kubernetes `exec` stdin is
/// SILENTLY TRUNCATED when the only process holding stdin is the reader itself —
/// which is the shape of both a directly-invoked consumer (`psql …`, how users
/// actually write this) and `sh -c 'cat > f'` (the shell EXECS INTO the command,
/// replacing itself). Measured on kind with an 8 MiB payload: 131,072 bytes landed
/// out of 8,388,608, while `write_all` returned **Ok**. `kubectl exec -i`
/// reproduces it identically, so this is the platform's behaviour and not a client
/// bug to route around.
///
/// Keeping a parent shell alive fixes it completely — the same 8 MiB arrives whole.
/// The trailing `exit $?` does double duty: it propagates the consumer's exit code
/// (verified 0→0, 7→7, 1→1, which matters because success is decided from the exec
/// `Status`), and being a SECOND statement it defeats the shell's
/// exec-the-last-command optimisation, which is what re-creates the broken shape.
///
/// argv rides as POSITIONAL PARAMETERS (`"$@"`), never interpolated into the script
/// text, so an argument containing spaces or shell metacharacters is passed through
/// as one argument and cannot be re-parsed as shell syntax. Verified: an argument of
/// `two words; rm -rf /` arrives intact as `$1`.
///
/// The cost is that the target container must have `/bin/sh`. That is a real
/// constraint (a distroless consumer has none) and it is documented; failing loudly
/// there is strictly better than silently restoring a fraction of the data.
pub fn stdin_holding_command(argv: &[String]) -> Vec<String> {
    let mut out = vec![
        "sh".to_string(),
        "-c".to_string(),
        r#""$@"; exit $?"#.to_string(),
        STREAM_WRAPPER_ARGV0.to_string(),
    ];
    out.extend_from_slice(argv);
    out
}
