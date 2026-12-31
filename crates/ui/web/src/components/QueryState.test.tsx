import type { UseQueryResult } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import type { Problem } from "../api/types";
import { EmptyState } from "./EmptyState";
import { QueryState } from "./QueryState";

const unavailable: Problem = {
  type: "urn:kopiur:problem:unavailable",
  title: "Service Unavailable",
  status: 503,
  detail: "The apiserver did not answer.",
  what: "The apiserver did not answer.",
  why: "It may be restarting.",
  fix: "wait a moment and retry",
  kubeReason: null,
};

/** A query in one state, shaped as far as `QueryState` reads it. */
function query<T>(state: Record<string, unknown>): UseQueryResult<T> {
  return {
    isPending: false,
    isError: false,
    refetch: vi.fn(),
    ...state,
  } as unknown as UseQueryResult<T>;
}

function ladder(q: UseQueryResult<string[]>) {
  return (
    <QueryState
      query={q}
      what="policies"
      rows={3}
      isEmpty={(data) => data.length === 0}
      empty={<EmptyState title="No policies">Create one.</EmptyState>}
    >
      {(data) => (
        <ul aria-label="Rows">
          {data.map((row) => (
            <li key={row}>{row}</li>
          ))}
        </ul>
      )}
    </QueryState>
  );
}

describe("QueryState", () => {
  it("renders the skeleton while the read is pending", () => {
    render(ladder(query({ isPending: true })));
    expect(screen.getByRole("status")).toHaveTextContent("Loading policies");
  });

  it("renders the problem with a retry that refetches when the read fails", async () => {
    const refetch = vi.fn();
    render(
      ladder(
        query({
          isError: true,
          error: { problem: unavailable },
          refetch,
        }),
      ),
    );
    expect(screen.getByText("Could not load policies")).toBeInTheDocument();
    expect(screen.getByText(/did not answer/)).toBeInTheDocument();
    await userEvent.setup().click(screen.getByRole("button", { name: "Retry" }));
    expect(refetch).toHaveBeenCalledOnce();
  });

  it("keeps the rows it has when a later refresh fails, and says so with a retry", async () => {
    const refetch = vi.fn();
    render(
      ladder(
        query({
          isError: true,
          error: { problem: unavailable },
          data: ["nightly", "weekly"],
          dataUpdatedAt: Date.parse("2026-10-08T02:20:00"),
          refetch,
        }),
      ),
    );
    expect(screen.getByRole("list", { name: "Rows" })).toHaveTextContent("nightlyweekly");
    expect(screen.queryByText("Could not load policies")).toBeNull();
    const notice = screen.getByRole("status");
    expect(notice).toHaveTextContent("Could not refresh; showing data from 02:20:00");
    expect(notice).toHaveTextContent("The apiserver did not answer.");
    await userEvent.setup().click(screen.getByRole("button", { name: "Retry" }));
    expect(refetch).toHaveBeenCalledOnce();
  });

  it("keeps an empty answer's empty state through a failed refresh", () => {
    render(
      ladder(query({ isError: true, error: { problem: unavailable }, data: [], dataUpdatedAt: 1 })),
    );
    expect(screen.getByText("No policies")).toBeInTheDocument();
    expect(screen.getByText(/Could not refresh/)).toBeInTheDocument();
  });

  it.each([403, 404])("replaces the rows when a refresh answers %i", (status) => {
    render(
      ladder(
        query({
          isError: true,
          error: { problem: { ...unavailable, status } },
          data: ["nightly"],
          dataUpdatedAt: 1,
        }),
      ),
    );
    expect(screen.queryByRole("list", { name: "Rows" })).toBeNull();
    expect(screen.queryByText(/Could not refresh/)).toBeNull();
  });

  it("renders the route's empty state for an empty answer", () => {
    render(ladder(query({ data: [] })));
    expect(screen.getByText("No policies")).toBeInTheDocument();
    expect(screen.queryByRole("list")).toBeNull();
  });

  it("renders children with the data otherwise", () => {
    render(ladder(query({ data: ["nightly", "weekly"] })));
    expect(screen.getByRole("list", { name: "Rows" })).toHaveTextContent("nightlyweekly");
    expect(screen.queryByText("No policies")).toBeNull();
  });
});
