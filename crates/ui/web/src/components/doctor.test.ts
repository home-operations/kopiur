import { describe, expect, it, vi } from "vitest";

import type { DoctorCheckView, DoctorOutcomeView } from "../api/types";
import {
  credentialsNotPermitted,
  credentialsUnreadable,
  serverCheck,
  serverReport,
} from "../testing/doctorFixture";
import {
  DOCTOR_DEFAULTS,
  OVERVIEW_DOCTOR_CHECKS,
  doctorOutcomeLamp,
  summarizeDoctor,
} from "./doctor";

/** An outcome a newer server might send that this bundle's union lacks. */
const unheardOf = (word: string) => word as DoctorOutcomeView;

describe("doctorOutcomeLamp", () => {
  it("maps the four outcomes onto four distinct lamps, each with a word", () => {
    expect(doctorOutcomeLamp("Pass")).toMatchObject({ key: "healthy", word: "Pass" });
    expect(doctorOutcomeLamp("Warn")).toMatchObject({ key: "degraded", word: "Warn" });
    expect(doctorOutcomeLamp("Fail")).toMatchObject({ key: "failed", word: "Fail" });
    // Not a warning: the console does not know, because the viewer may not ask.
    expect(doctorOutcomeLamp("NotPermitted")).toMatchObject({
      key: "unknown",
      word: "Not permitted",
    });
    const outcomes: DoctorOutcomeView[] = ["Pass", "Warn", "Fail", "NotPermitted"];
    expect(new Set(outcomes.map((o) => doctorOutcomeLamp(o).icon)).size).toBe(4);
  });

  it("renders an outcome this bundle has never seen as unknown, never as a pass", () => {
    // `DoctorOutcomeView` has no fallback variant, and a newer server can
    // still send a word this bundle lacks: the default arm must not assume OK.
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    expect(doctorOutcomeLamp(unheardOf("Skipped"))).toMatchObject({
      key: "unknown",
      word: "Skipped",
    });
    expect(doctorOutcomeLamp(unheardOf(""))).toMatchObject({ key: "unknown", word: "Unknown" });
    expect(doctorOutcomeLamp(unheardOf("pass"))).toMatchObject({ key: "unknown", word: "pass" });
    warn.mockRestore();
  });
});

describe("summarizeDoctor", () => {
  it("counts the server's report by outcome, not from the exit code", () => {
    // The console user's run: the probe and the two checks that read the
    // refused SnapshotSchedule listing are not permitted, the blocked
    // Snapshot fails, and the rest pass — including
    // `credentials-present`, which could not read the Secret but passes on
    // the controller's connect.
    expect(summarizeDoctor(serverReport.checks)).toEqual({
      pass: 7,
      warn: 0,
      notPermitted: 3,
      fail: 1,
      other: 0,
      total: 11,
    });
  });

  it("counts a check the viewer may not run as a permission gap, never as a cluster warning", () => {
    const summary = summarizeDoctor([
      serverCheck("crds-installed"),
      serverCheck("webhook-admits"),
      credentialsNotPermitted,
    ]);
    expect(summary).toEqual({ pass: 1, warn: 0, notPermitted: 2, fail: 0, other: 0, total: 3 });
  });

  it("reads the outcome and nothing else: a check's words never change its count", () => {
    // A pass that carries a denial is a pass; a warning is a warning even
    // when its sentence looks like a permission problem. The server decides
    // which is which and says so in `outcome` (#798).
    const noted = serverCheck("credentials-present");
    expect(noted.denied).toHaveLength(1);
    const lookalike: DoctorCheckView = {
      ...credentialsUnreadable,
      what: `${noted.denied[0]?.sentence ?? ""}; ${noted.denied[0]?.fix ?? ""}`,
    };
    expect(summarizeDoctor([noted, credentialsUnreadable, lookalike])).toMatchObject({
      pass: 1,
      warn: 2,
      notPermitted: 0,
    });
  });

  it("counts an outcome this bundle cannot read apart from everything else", () => {
    const unread: DoctorCheckView = {
      ...serverCheck("crds-installed"),
      outcome: unheardOf("Weird"),
    };
    expect(summarizeDoctor([unread])).toMatchObject({ pass: 0, other: 1, total: 1 });
  });
});

describe("the SPA never reads a doctor message to classify it", () => {
  it("has no substring test on a check's words in the doctor components", async () => {
    // The ratchet beside `no_rust_source_carries_the_old_permission_marker`
    // (crates/ops): the server types a denial, so these files have no reason
    // to search `what`, and the old marker has no reason to exist here.
    const { readFileSync } = await import("node:fs");
    const { join } = await import("node:path");
    const marker = "(RBAC)";
    for (const file of ["doctor.ts", "DoctorChecks.tsx"]) {
      const source = readFileSync(join(process.cwd(), "src", "components", file), "utf8");
      expect(source, file).not.toContain(marker);
      expect(source, file).not.toMatch(/\.(includes|startsWith|endsWith|match|search)\(/);
    }
  });
});

describe("OVERVIEW_DOCTOR_CHECKS", () => {
  it("names only checks the server knows, so the subset cannot 400 the landing page", () => {
    // `crates/ui/src/api/doctor.rs::check_id` over `DoctorCheck::ALL`. An id
    // nothing matches is a 400 naming every valid one, which would blank the
    // one screen an operator opens when they suspect something is wrong.
    const ALL = [
      "crds-installed",
      "controller-running",
      "webhook-running",
      "webhook-admits",
      "repositories-ready",
      "credentials-present",
      "snapshot-replications",
      "no-stuck-work",
      "recent-failures",
      "run-outcomes",
      "recent-warnings",
    ];
    for (const id of OVERVIEW_DOCTOR_CHECKS) {
      expect(ALL, id).toContain(id);
    }
    expect(new Set(OVERVIEW_DOCTOR_CHECKS).size).toBe(OVERVIEW_DOCTOR_CHECKS.length);
  });

  it("leaves out the three heaviest reads and keeps every cheap failure the overview renders", () => {
    // The overview lists failing checks with their fix text, so it asks for
    // the checks that can fail — minus the two whose cost is the reason the
    // suite could not be run on every visit, and minus the Events list, which
    // only ever warns and is therefore never rendered here.
    expect(OVERVIEW_DOCTOR_CHECKS).not.toContain("webhook-admits");
    expect(OVERVIEW_DOCTOR_CHECKS).not.toContain("credentials-present");
    expect(OVERVIEW_DOCTOR_CHECKS).not.toContain("recent-warnings");
    for (const id of [
      "crds-installed",
      "controller-running",
      "webhook-running",
      "repositories-ready",
      "snapshot-replications",
      "no-stuck-work",
      "recent-failures",
      "run-outcomes",
    ]) {
      expect(OVERVIEW_DOCTOR_CHECKS, id).toContain(id);
    }
  });
});

describe("DOCTOR_DEFAULTS", () => {
  it("matches the server's defaults so an empty control means what the server does", () => {
    // `crates/ui/src/api/doctor.rs`: DEFAULT_STUCK_THRESHOLD 1h, DEFAULT_FAILURE_LOOKBACK 24h.
    expect(DOCTOR_DEFAULTS).toEqual({ stuckThreshold: "1h", failureLookback: "24h" });
  });
});
