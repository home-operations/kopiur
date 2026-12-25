import { focusManager } from "@tanstack/react-query";
import { act, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  calledPaths,
  jsonResponse,
  mockApi,
  problemResponse,
  renderWithClient,
} from "../../test-utils";
import type { Problem, RestorePhaseView, RestoreRow } from "../types";
import { useDoctor, useGates, useGraph, useMe, useRestores, useSnapshotSearch } from "../hooks";
import { noteAction } from "./polling";

const row = (phase: RestorePhaseView): RestoreRow => ({
  namespace: "media",
  name: "r1",
  phase,
  targetKind: "pvcRef",
  claims: [],
});

const unavailable: Problem = {
  type: "urn:kopiur:problem:unavailable",
  title: "Unavailable",
  status: 503,
  detail: "down",
  what: "The apiserver did not answer.",
  why: "It may be restarting.",
  fix: "wait",
};

const rendered = vi.fn();
function Restores() {
  const restores = useRestores("media");
  rendered();
  return <p>{restores.data?.map((r) => JSON.stringify(r.phase)).join(",") ?? "waiting"}</p>;
}

const reads = (path: string) => calledPaths().filter((p) => p.startsWith(path)).length;
const advance = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

beforeEach(() => {
  vi.useFakeTimers();
  rendered.mockClear();
});

afterEach(() => {
  vi.useRealTimers();
  focusManager.setFocused(undefined);
});

describe("polling", () => {
  it("re-reads a list at the idle pace when nothing is running", async () => {
    mockApi({ "/api/v1/restores": jsonResponse([row("completed")]) });
    renderWithClient(<Restores />);
    await advance(100);
    expect(screen.getByText('"completed"')).toBeInTheDocument();
    expect(reads("/api/v1/restores")).toBe(1);
    await advance(19_000);
    expect(reads("/api/v1/restores")).toBe(1);
    await advance(1_500);
    expect(reads("/api/v1/restores")).toBe(2);
  });

  it("re-reads about every 5s while something is running, and slows when it finishes", async () => {
    let phase: RestorePhaseView = "restoring";
    mockApi({ "/api/v1/restores": () => jsonResponse([row(phase)]) });
    renderWithClient(<Restores />);
    await advance(100);
    await advance(5_100);
    expect(reads("/api/v1/restores")).toBe(2);
    phase = "completed";
    await advance(5_100);
    expect(reads("/api/v1/restores")).toBe(3);
    expect(screen.getByText('"completed"')).toBeInTheDocument();
    await advance(10_000);
    expect(reads("/api/v1/restores")).toBe(3);
  });

  it("does not re-render its reader when a poll brings the same answer", async () => {
    mockApi({ "/api/v1/restores": () => jsonResponse([row("completed")]) });
    renderWithClient(<Restores />);
    await advance(100);
    const settled = rendered.mock.calls.length;
    await advance(61_000);
    expect(reads("/api/v1/restores")).toBeGreaterThanOrEqual(3);
    expect(rendered.mock.calls.length).toBe(settled);
  });

  it("does not poll while the tab is hidden, and catches up when it is shown", async () => {
    mockApi({ "/api/v1/restores": jsonResponse([row("restoring")]) });
    renderWithClient(<Restores />);
    await advance(100);
    focusManager.setFocused(false);
    await advance(60_000);
    expect(reads("/api/v1/restores")).toBe(1);
    await act(async () => {
      focusManager.setFocused(true);
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(reads("/api/v1/restores")).toBe(2);
  });

  it("backs off while the read keeps failing, and recovers on a good answer", async () => {
    let failing = false;
    mockApi({
      "/api/v1/restores": () =>
        failing ? problemResponse(unavailable) : jsonResponse([row("restoring")]),
    });
    renderWithClient(<Restores />);
    await advance(100);
    failing = true;
    await advance(5_100); // read 2 fails → wait 10s
    expect(reads("/api/v1/restores")).toBe(2);
    await advance(5_100);
    expect(reads("/api/v1/restores")).toBe(2);
    await advance(5_000); // read 3 fails → wait 20s
    expect(reads("/api/v1/restores")).toBe(3);
    await advance(15_000);
    expect(reads("/api/v1/restores")).toBe(3);
    failing = false;
    await advance(5_100); // read 4 succeeds → back to 5s
    expect(reads("/api/v1/restores")).toBe(4);
    await advance(5_100);
    expect(reads("/api/v1/restores")).toBe(5);
  });

  it("reads at the busy pace for a while after an action, whatever the answer shows", async () => {
    mockApi({ "/api/v1/restores": () => jsonResponse([row("completed")]) });
    const { client } = renderWithClient(<Restores />);
    await advance(100);
    noteAction(client);
    await act(() => client.invalidateQueries({ queryKey: ["restores"] }));
    const after = reads("/api/v1/restores");
    await advance(5_100);
    expect(reads("/api/v1/restores")).toBe(after + 1);
  });

  it("does not speed a slow read up after an action: the doctor subset keeps its own pace", async () => {
    mockApi({
      "/api/v1/doctor": jsonResponse({ checks: [], ranAt: "2026-10-08T02:00:00Z" }),
      "/api/v1/graph": jsonResponse({ nodes: [], edges: [], generatedAt: "" }),
    });
    function Probe() {
      useDoctor({ namespace: "media", checks: ["crds-installed"] });
      useGraph("media");
      return null;
    }
    const { client } = renderWithClient(<Probe />);
    await advance(100);
    noteAction(client);
    await act(() => client.invalidateQueries());
    const doctor = reads("/api/v1/doctor");
    const graph = reads("/api/v1/graph");
    await advance(25_000);
    expect(reads("/api/v1/doctor")).toBe(doctor);
    expect(reads("/api/v1/graph")).toBe(graph);
  });

  it("never polls the full doctor, the gate registry, /me or a search; the doctor subset polls slowly", async () => {
    mockApi({
      "/api/v1/doctor": jsonResponse({ checks: [], ranAt: "2026-10-08T02:00:00Z" }),
      "/api/v1/gates": jsonResponse([]),
      "/api/v1/snapshots": jsonResponse({ items: [], total: 0, offset: 0, limit: 10 }),
    });
    function Probe() {
      useDoctor({ namespace: "media" });
      useDoctor({ namespace: "media", checks: ["crds-installed"] });
      useGates();
      useMe("media");
      useSnapshotSearch("night", "media");
      return null;
    }
    renderWithClient(<Probe />);
    await advance(100);
    const full = () => calledPaths().filter((p) => p === "/api/v1/doctor?namespace=media").length;
    const subset = () => calledPaths().filter((p) => p.includes("checks=")).length;
    expect([full(), subset()]).toEqual([1, 1]);
    await advance(50_000);
    expect(subset()).toBe(1);
    await advance(15_000);
    expect(subset()).toBe(2);
    await advance(240_000);
    expect(full()).toBe(1);
    expect(reads("/api/v1/gates")).toBe(1);
    expect(reads("/api/v1/me")).toBe(1);
    expect(reads("/api/v1/snapshots")).toBe(1);
  });
});
