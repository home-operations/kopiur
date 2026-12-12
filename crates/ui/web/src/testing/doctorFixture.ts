/**
 * The doctor rows the SPA's tests render, exactly as the server emits them.
 *
 * `doctorReport.json` is not written by hand: `crates/ui/tests/doctor_parity.rs`
 * builds it from the real checks (`credentials_outcome`,
 * `classify_admission_probe`, `work_checks`) through the real projection
 * (`view_report` / `view_check`), and fails when the committed file differs.
 * So a test here cannot pass against words or a shape the server stopped
 * sending — which is how the console came to search a message for a marker
 * the server no longer wrote (#798). Regenerate it with:
 *
 *     KOPIUR_UPDATE_FIXTURES=1 cargo test -p kopiur-ui --test doctor_parity
 *
 * The report is a console user's run: they may not create SnapshotPolicies
 * (`webhook-admits` is not permitted), may not read the credential Secret
 * the controller has connected with (`credentials-present` passes with a
 * note), and may not list SnapshotSchedules while a Snapshot is blocked
 * (`no-stuck-work` fails beside a denial, `recent-failures` and
 * `run-outcomes` are not permitted).
 *
 * Test-only, like `css.ts`.
 */

import type { DoctorCheckView, DoctorReportView } from "../api/types";

import fixture from "./doctorReport.json";

// The JSON import types every outcome as `string`; the Rust test above is
// what proves each one is a `DoctorOutcomeView`.
const typed = fixture as unknown as {
  report: DoctorReportView;
  credentialsNotPermitted: DoctorCheckView;
  credentialsUnreadable: DoctorCheckView;
};

/** The console user's full report: eleven checks, one failing. */
export const serverReport: DoctorReportView = typed.report;

/** `credentials-present` when the Secret read is refused and nothing vouches for it. */
export const credentialsNotPermitted: DoctorCheckView = typed.credentialsNotPermitted;

/** `credentials-present` when the Secret read failed for another reason: a plain warning. */
export const credentialsUnreadable: DoctorCheckView = typed.credentialsUnreadable;

/** One row of [`serverReport`] by its check id. */
export function serverCheck(id: string): DoctorCheckView {
  const check = serverReport.checks.find((c) => c.check === id);
  if (check === undefined) {
    throw new Error(`the server fixture has no check ${id}`);
  }
  return check;
}
