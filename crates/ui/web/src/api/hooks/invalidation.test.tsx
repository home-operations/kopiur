import { act } from "@testing-library/react";
import { useEffect } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { calledPaths, jsonResponse, mockApi, renderWithClient } from "../../test-utils";
import type { ActionReceipt } from "../types";
import {
  useDeleteSnapshot,
  useDoctor,
  useMaintenance,
  useMaintenanceRun,
  useOverview,
  usePolicies,
  useRepositories,
  useReplicationRun,
  useSnapshots,
  useStartSession,
  useStatus,
} from "../hooks";
import { SECOND_INVALIDATION_MS } from "./core";

const receipt: ActionReceipt = { kind: "Maintenance", created: [], note: null, requestedAt: null };

interface Actions {
  maintenanceRun: ReturnType<typeof useMaintenanceRun>;
  deleteSnapshot: ReturnType<typeof useDeleteSnapshot>;
  startSession: ReturnType<typeof useStartSession>;
  replicationRun: ReturnType<typeof useReplicationRun>;
}

let mounted: Actions | null = null;

/** The actions of the mounted probe. */
function actions(): Actions {
  if (mounted === null) throw new Error("mount() first");
  return mounted;
}

/** Mounts every read an action might make stale, and hands the test the actions. */
function Reads() {
  useOverview("media");
  useStatus("media");
  useDoctor({ namespace: "media", checks: ["crds-installed"] });
  useDoctor({ namespace: "media" });
  useRepositories("media");
  usePolicies("media");
  useMaintenance("media");
  useSnapshots({ namespace: "media" });
  const maintenanceRun = useMaintenanceRun();
  const deleteSnapshot = useDeleteSnapshot();
  const startSession = useStartSession();
  const replicationRun = useReplicationRun();
  useEffect(() => {
    mounted = { maintenanceRun, deleteSnapshot, startSession, replicationRun };
  });
  return null;
}

const SUBSET = "/api/v1/doctor?namespace=media&checks=crds-installed";
const FULL = "/api/v1/doctor?namespace=media";
const count = (path: string) => calledPaths().filter((p) => p === path).length;
const prefix = (path: string) => calledPaths().filter((p) => p.startsWith(path)).length;

async function mount() {
  mockApi({
    "/api/v1/overview": jsonResponse({ kinds: [], snapshotWindowHours: 24, generatedAt: "" }),
    "/api/v1/status": jsonResponse({ report: {}, now: "2026-10-08T02:00:00Z" }),
    "/api/v1/doctor": jsonResponse({ checks: [], ranAt: "2026-10-08T02:00:00Z" }),
    "/api/v1/repositories": jsonResponse([]),
    "/api/v1/policies": jsonResponse([]),
    "/api/v1/maintenance": jsonResponse([]),
    "/api/v1/snapshots": jsonResponse({ items: [], total: 0, offset: 0, limit: 200 }),
    "/api/v1/snapshots/media/nightly-1": jsonResponse(receipt),
    "/api/v1/snapshots/media/nightly-1/session": jsonResponse({ namespace: "media", job: "j" }),
    "/api/v1/actions/maintenance-run": jsonResponse(receipt),
    "/api/v1/actions/replication-run": jsonResponse(receipt),
  });
  renderWithClient(<Reads />);
  await act(() => vi.advanceTimersByTimeAsync(50));
}

/** Run one action to completion, without letting the delayed second pass fire. */
async function run(start: () => Promise<unknown>) {
  await act(async () => {
    await start();
    await vi.advanceTimersByTimeAsync(50);
  });
}

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("what an action makes stale", () => {
  it("every action re-reads the overview and its doctor subset, never the full doctor", async () => {
    await mount();
    await run(() => actions().replicationRun.mutateAsync({ namespace: "media", name: "r" }));
    expect(prefix("/api/v1/overview")).toBe(2);
    expect(count(SUBSET)).toBe(2);
    expect(count(FULL)).toBe(1);
  });

  it("re-reads once more a little later: the server answers from a watch cache that can lag", async () => {
    await mount();
    await run(() => actions().replicationRun.mutateAsync({ namespace: "media", name: "r" }));
    expect(prefix("/api/v1/overview")).toBe(2);
    expect(prefix("/api/v1/status")).toBe(2);
    await act(() => vi.advanceTimersByTimeAsync(SECOND_INVALIDATION_MS));
    expect(prefix("/api/v1/overview")).toBe(3);
    expect(prefix("/api/v1/status")).toBe(3);
    expect(count(SUBSET)).toBe(3);
    expect(count(FULL)).toBe(1);
    // Once, not for ever (the next reads are the poll's, seconds away).
    await act(() => vi.advanceTimersByTimeAsync(SECOND_INVALIDATION_MS));
    expect(prefix("/api/v1/overview")).toBe(3);
  });

  it("a refused action re-reads too: it may still have changed what should be on screen", async () => {
    await mount();
    // No mock for this snapshot: the delete answers 404.
    await run(() =>
      actions()
        .deleteSnapshot.mutateAsync({ namespace: "media", name: "gone" })
        .catch(() => null),
    );
    expect(prefix("/api/v1/overview")).toBe(2);
  });

  it("a maintenance run re-reads the repositories it compacts", async () => {
    await mount();
    await run(() =>
      actions().maintenanceRun.mutateAsync({ namespace: "media", name: "nas", mode: "quick" }),
    );
    expect(prefix("/api/v1/repositories")).toBe(2);
    expect(prefix("/api/v1/maintenance")).toBe(2);
  });

  it("deleting a snapshot re-reads the policies whose counts it changes", async () => {
    await mount();
    await run(() =>
      actions().deleteSnapshot.mutateAsync({ namespace: "media", name: "nightly-1" }),
    );
    expect(prefix("/api/v1/policies")).toBe(2);
    expect(prefix("/api/v1/snapshots?")).toBe(2);
  });

  it("starting a browse session re-reads the repositories that list their sessions", async () => {
    await mount();
    await run(() =>
      actions().startSession.mutateAsync({ namespace: "media", name: "nightly-1", body: {} }),
    );
    expect(prefix("/api/v1/repositories")).toBe(2);
  });
});
