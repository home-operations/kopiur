import { describe, expect, it } from "vitest";

import type { RestoreRow } from "../api/types";
import { restoreStart } from "./restore";

const row = (over: Partial<RestoreRow>): RestoreRow => ({
  namespace: "media",
  name: "bring-back",
  targetKind: "Pvc",
  claims: [],
  ...over,
});

describe("restoreStart", () => {
  it("is the recorded instant when there is one", () => {
    expect(restoreStart(row({ phase: "restoring", startTime: "2026-09-10T12:00:00Z" }))).toEqual({
      at: "2026-09-10T12:00:00Z",
    });
  });

  it("is not started while it waits", () => {
    for (const phase of ["pending", "resolving"] as const) {
      expect(restoreStart(row({ phase }))).toEqual({ absent: "not started" });
    }
    expect(restoreStart(row({}))).toEqual({ absent: "not started" });
  });

  it("never says not started of a restore that ran or finished", () => {
    const ran: Partial<RestoreRow>[] = [
      { phase: "completed" },
      { phase: "failed" },
      { phase: "restoring" },
      { phase: "pending", endTime: "2026-09-10T12:05:00Z" },
      { phase: "pending", bytesRestored: 4096 },
      { phase: "pending", filesRestored: 3 },
      // A phase this bundle cannot read: nothing says it did not start.
      { phase: { unknown: { raw: "Verifying" } } },
    ];
    for (const over of ran) {
      expect(restoreStart(row(over))).toEqual({ absent: "start not recorded" });
    }
  });
});
