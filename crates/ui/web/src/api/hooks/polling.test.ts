import { QueryClient } from "@tanstack/react-query";
import { describe, expect, it } from "vitest";

import { POLL, actionBoostUntil, noteAction, pollDelay, pollInterval } from "./polling";

describe("pollDelay", () => {
  it("is about 5s while something is running and the idle pace otherwise", () => {
    expect(pollDelay({ busy: true, idle: POLL.idle, failures: 0 })).toBe(5_000);
    expect(pollDelay({ busy: false, idle: POLL.idle, failures: 0 })).toBe(POLL.idle);
    expect(POLL.idle).toBeGreaterThanOrEqual(15_000);
    expect(POLL.idle).toBeLessThanOrEqual(30_000);
  });

  it("doubles for each failure in a row, up to a ceiling", () => {
    const delays = [1, 2, 3, 4, 5, 9].map((failures) =>
      pollDelay({ busy: true, idle: POLL.idle, failures }),
    );
    expect(delays).toEqual([10_000, 20_000, 40_000, 80_000, POLL.ceiling, POLL.ceiling]);
    expect(pollDelay({ busy: false, idle: POLL.slow, failures: 1 })).toBe(POLL.ceiling);
  });

  it("never goes below the ceiling's worth of patience for a slow read that is failing", () => {
    expect(pollDelay({ busy: false, idle: POLL.slow, failures: 0 })).toBe(POLL.slow);
  });
});

describe("noteAction", () => {
  it("marks the client as busy for a while after an action, and only that client", () => {
    const client = new QueryClient();
    const other = new QueryClient();
    expect(actionBoostUntil(client)).toBe(0);
    noteAction(client, 1_000);
    expect(actionBoostUntil(client)).toBe(1_000 + POLL.boost);
    expect(actionBoostUntil(other)).toBe(0);
  });
});

describe("pollInterval", () => {
  /** A real query holding `data`, as TanStack hands one to the interval. */
  function holding<T>(client: QueryClient, data: T) {
    client.setQueryData(["probe"], data);
    const query = client.getQueryCache().find<T>({ queryKey: ["probe"] });
    if (query === undefined) throw new Error("the probe query was not cached");
    return query;
  }

  it("follows what the latest answer shows", () => {
    const client = new QueryClient();
    const interval = pollInterval<boolean>(client, { idle: POLL.idle, busy: (running) => running });
    expect(interval(holding(client, true))).toBe(POLL.busy);
    expect(interval(holding(client, false))).toBe(POLL.idle);
  });

  it("treats an answer its predicate cannot read as nothing running, rather than throwing", () => {
    const client = new QueryClient();
    const interval = pollInterval<{ items: string[] }>(client, {
      idle: POLL.idle,
      busy: (page) => page.items.includes("running"),
    });
    // What a server that is not this one's might send: no `items` at all.
    expect(interval(holding(client, {} as { items: string[] }))).toBe(POLL.idle);
  });

  describe("work that has stopped moving", () => {
    /** A clock the test moves, and the interval under it. */
    function paced<T>(busy: (data: T) => boolean | string) {
      const client = new QueryClient();
      let at = 1_000_000;
      const interval = pollInterval<T>(client, { idle: POLL.idle, busy }, () => at);
      return {
        client,
        interval,
        pass: (ms: number) => {
          at += ms;
        },
      };
    }

    it("keeps the busy pace only while the answer keeps changing", () => {
      const { client, interval, pass } = paced<{ phase: string }>((row) => row.phase === "pending");
      // Parked on something only a person can fix: the same answer, poll after poll.
      const parked = { phase: "pending" };
      expect(interval(holding(client, parked))).toBe(POLL.busy);
      pass(POLL.settle - 1);
      expect(interval(holding(client, parked))).toBe(POLL.busy);
      pass(2);
      expect(interval(holding(client, parked))).toBe(POLL.idle);
      pass(600_000);
      expect(interval(holding(client, parked))).toBe(POLL.idle);
    });

    it("picks the busy pace up again when the work moves", () => {
      const { client, interval, pass } = paced<{ phase: string; files: number }>(
        (row) => row.phase === "running",
      );
      expect(interval(holding(client, { phase: "running", files: 1 }))).toBe(POLL.busy);
      pass(POLL.settle + 1);
      // A new answer (TanStack keeps the old object when nothing changed).
      expect(interval(holding(client, { phase: "running", files: 2 }))).toBe(POLL.busy);
    });

    it("judges an answer that always differs by the work it names, not by its timestamp", () => {
      const { client, interval, pass } = paced<{ now: number; inFlight: number }>((status) =>
        status.inFlight > 0 ? String(status.inFlight) : false,
      );
      expect(interval(holding(client, { now: 1, inFlight: 2 }))).toBe(POLL.busy);
      pass(POLL.settle + 1);
      // Same two things in flight a minute on; only the clock moved.
      expect(interval(holding(client, { now: 2, inFlight: 2 }))).toBe(POLL.idle);
      // One finished: something is happening again.
      expect(interval(holding(client, { now: 3, inFlight: 1 }))).toBe(POLL.busy);
    });

    it("starts over once the work is done", () => {
      const { client, interval, pass } = paced<{ phase: string }>((row) => row.phase === "pending");
      const parked = { phase: "pending" };
      interval(holding(client, parked));
      pass(POLL.settle + 1);
      expect(interval(holding(client, parked))).toBe(POLL.idle);
      expect(interval(holding(client, { phase: "done" }))).toBe(POLL.idle);
      expect(interval(holding(client, { phase: "pending" }))).toBe(POLL.busy);
    });
  });
});
