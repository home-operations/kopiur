//! Behavioural pins of the shared bootstrap state machine, asserted for BOTH
//! repository kinds (WI-26; arbiter verdict CTL-C-1).

mod creds;
mod reverify_retry;
mod status_writers;
mod storage_stats;
mod work_spec;
