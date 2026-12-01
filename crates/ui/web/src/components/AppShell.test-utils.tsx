/**
 * Shared fixtures for the AppShell tests: the signed-in user, a fetch mock that
 * answers `/me` and an empty list for everything else, and a mount of the real
 * route tree at a path.
 */

import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, createMemoryHistory, createRouter } from "@tanstack/react-router";
import { render } from "@testing-library/react";
import { vi } from "vitest";
import createFetchMock from "vitest-fetch-mock";

import { createQueryClient } from "../api/queryClient";
import type { Me } from "../api/types";
import { routeTree } from "../routeTree.gen";

export const fetchMock = createFetchMock(vi);
fetchMock.enableMocks();

export const alice: Me = {
  user: "alice",
  groups: ["platform", "oncall"],
  droppedGroups: [],
  email: "alice@example.test",
  source: "trustedHeaders",
  namespace: null,
  can: {
    createSnapshots: true,
    deleteSnapshots: false,
    createRestores: true,
    patchPolicies: true,
    patchSchedules: true,
    patchRepositories: false,
    patchClusterRepositories: false,
    patchMaintenances: true,
    patchRepositoryReplications: false,
    patchSnapshotReplications: false,
    createSessionJobs: true,
    deleteSessionJobs: true,
    execSessions: false,
  },
};

/**
 * Every request answers as the shell needs it: `alice` for `/me`, and an
 * empty list for anything else.
 *
 * It used to answer `alice` to *every* path, which was harmless while the
 * routes it mounts were inert placeholders. They are real views now, and a
 * `Me` object is not a list — a list route handed one throws inside its own
 * `map`, the router's CatchBoundary swallows it, and the shell's assertions
 * fail with no hint that the body was the problem. Answering `[]` keeps these
 * tests about the shell rather than about whichever route happens to be
 * mounted under it.
 */
export function mockShell(me: Me = alice) {
  fetchMock.resetMocks();
  fetchMock.mockResponse((request) => {
    const url = new URL(request.url, "http://localhost");
    const body = url.pathname === "/api/v1/me" ? JSON.stringify(me) : "[]";
    return Promise.resolve(
      new Response(body, { status: 200, headers: { "content-type": "application/json" } }),
    );
  });
}

export function mountAt(path: string) {
  const router = createRouter({
    routeTree,
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  const client = createQueryClient();
  render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return router;
}
