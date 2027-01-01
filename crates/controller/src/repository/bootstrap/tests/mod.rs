//! Behavioural pins of the shared bootstrap state machine, asserted for BOTH
//! repository kinds (WI-26; arbiter verdict CTL-C-1).

mod creds;
mod golden_direct;
mod label_values;
mod reverify_retry;
mod server;
mod server_lifecycle;
mod server_refusal_event;
mod server_retry;
mod server_rewritten_secret;
mod status_writers;
mod storage_stats;
mod work_spec;
