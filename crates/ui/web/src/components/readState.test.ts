import { describe, expect, it } from "vitest";

import type { Problem } from "../api/types";
import { type ReadLike, readState } from "./readState";

function problem(status: number): Problem {
  return {
    type: `urn:kopiur:problem:${String(status)}`,
    title: "A problem",
    status,
    detail: "It failed.",
    what: "It failed.",
    why: "Because.",
    fix: "retry",
  };
}

function read(state: Partial<ReadLike<string[]>>): ReadLike<string[]> {
  return { isError: false, error: null, data: undefined, dataUpdatedAt: 0, ...state };
}

describe("readState", () => {
  it("is loading while there is neither an answer nor a failure", () => {
    expect(readState(read({}))).toEqual({ state: "loading" });
  });

  it("is ready, and not stale, on a plain answer", () => {
    expect(readState(read({ data: ["a"], dataUpdatedAt: 5 }))).toEqual({
      state: "ready",
      data: ["a"],
      stale: null,
    });
  });

  it("is failed when the first read fails: there is nothing older to show", () => {
    expect(readState(read({ isError: true, error: { problem: problem(503) } }))).toEqual({
      state: "failed",
      problem: problem(503),
    });
  });

  it("keeps the last answer when a later refresh fails, and says when it is from", () => {
    const state = readState(
      read({ isError: true, error: { problem: problem(503) }, data: ["a"], dataUpdatedAt: 1234 }),
    );
    expect(state).toEqual({
      state: "ready",
      data: ["a"],
      stale: { problem: problem(503), at: 1234 },
    });
  });

  it("keeps the last answer through a network failure too (status 0)", () => {
    const state = readState(
      read({ isError: true, error: { problem: problem(0) }, data: ["a"], dataUpdatedAt: 9 }),
    );
    expect(state.state).toBe("ready");
  });

  it.each([403, 404])(
    "drops the last answer on a %i: it is no longer the caller's to see, or no longer there",
    (status) => {
      expect(
        readState(
          read({
            isError: true,
            error: { problem: problem(status) },
            data: ["a"],
            dataUpdatedAt: 9,
          }),
        ),
      ).toEqual({ state: "failed", problem: problem(status) });
    },
  );
});
