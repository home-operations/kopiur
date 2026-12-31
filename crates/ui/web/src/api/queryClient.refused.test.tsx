import { act, screen, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { QueryState } from "../components/QueryState";
import { visibleData } from "../components/readState";
import { jsonResponse, mockApi, problemResponse, renderWithClient } from "../test-utils";
import { usePolicies } from "./hooks";
import type { Problem } from "./types";

const problem = (status: number): Problem => ({
  type: `urn:kopiur:problem:${String(status)}`,
  title: "x",
  status,
  detail: "x",
  what: `answered ${String(status)}`,
  why: "because",
  fix: "retry",
});

const row = {
  namespace: "media",
  name: "photos",
  repositories: [],
  multiRepo: false,
  suspended: false,
  readinessMode: "reconciled",
};

function Probe() {
  const policies = usePolicies("media");
  return (
    <>
      <p data-testid="beside">{visibleData(policies)?.length ?? "nothing"}</p>
      <QueryState query={policies} what="policies" isEmpty={(d) => d.length === 0} empty="none">
        {(data) => (
          <ul aria-label="Rows">
            {data.map((p) => (
              <li key={p.name}>{p.name}</li>
            ))}
          </ul>
        )}
      </QueryState>
    </>
  );
}

/** Read once well, then answer each refetch with the next status in `then`. */
async function sequence(then: readonly number[]) {
  let status = 200;
  mockApi({
    "/api/v1/policies": () =>
      status === 200 ? jsonResponse([row]) : problemResponse(problem(status)),
  });
  const { client } = renderWithClient(<Probe />);
  await screen.findByRole("list", { name: "Rows" });
  for (const next of then) {
    status = next;
    await act(() => client.refetchQueries({ queryKey: ["policies"] }));
  }
  return { client };
}

describe("data a 403 or 404 took off the screen", () => {
  it.each([403, 404])("stays off through a later 503, after a %i", async (refusal) => {
    const { client } = await sequence([refusal, 503]);
    await waitFor(() => {
      expect(screen.getByText("answered 503")).toBeInTheDocument();
    });
    // The failure, not the rows under a "could not refresh" notice.
    expect(screen.queryByRole("list", { name: "Rows" })).toBeNull();
    expect(screen.queryByText(/Could not refresh/)).toBeNull();
    expect(screen.getByTestId("beside")).toHaveTextContent("nothing");
    expect(client.getQueryData(["policies", { namespace: "media" }])).toBeUndefined();
  });

  it("comes back with the next successful read", async () => {
    await sequence([403, 503, 200]);
    expect(await screen.findByRole("list", { name: "Rows" })).toHaveTextContent("photos");
  });

  it("is kept through a 503 that no refusal preceded", async () => {
    const { client } = await sequence([503]);
    expect(await screen.findByText(/Could not refresh/)).toBeInTheDocument();
    expect(screen.getByRole("list", { name: "Rows" })).toHaveTextContent("photos");
    expect(client.getQueryData(["policies", { namespace: "media" }])).toHaveLength(1);
  });

  it("is dropped once, without asking again on its own", async () => {
    let reads = 0;
    mockApi({
      "/api/v1/policies": () => {
        reads += 1;
        return reads === 1 ? jsonResponse([row]) : problemResponse(problem(403));
      },
    });
    const { client } = renderWithClient(<Probe />);
    await screen.findByRole("list", { name: "Rows" });
    await act(() => client.refetchQueries({ queryKey: ["policies"] }));
    await act(() => new Promise((resolve) => setTimeout(resolve, 150)));
    expect(reads).toBe(2);
  });
});
