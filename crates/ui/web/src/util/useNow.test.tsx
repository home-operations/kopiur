import { act, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { relativeTime } from "./format";
import { clockSubscribers, useNow } from "./useNow";

const START = Date.parse("2026-10-08T02:00:00Z");

function Age({ at, every }: { at: string; every?: number }) {
  const now = useNow(every);
  return <p>{relativeTime(at, now)}</p>;
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(START);
});

afterEach(() => {
  vi.useRealTimers();
});

function advance(ms: number): void {
  act(() => {
    vi.advanceTimersByTime(ms);
  });
}

describe("useNow", () => {
  it("re-renders its reader as time passes, so a relative time does not go stale", () => {
    render(<Age at="2026-10-08T01:59:50Z" every={1_000} />);
    expect(screen.getByText("10s ago")).toBeInTheDocument();
    advance(3_000);
    expect(screen.getByText("13s ago")).toBeInTheDocument();
  });

  it("counts an expiry down", () => {
    render(<Age at="2026-10-08T02:00:30Z" every={1_000} />);
    expect(screen.getByText("in 30s")).toBeInTheDocument();
    advance(31_000);
    expect(screen.getByText("1s ago")).toBeInTheDocument();
  });

  it("ticks a slower reader only at its own pace", () => {
    render(<Age at="2026-10-08T01:59:50Z" every={10_000} />);
    advance(4_000);
    expect(screen.getByText("10s ago")).toBeInTheDocument();
    advance(6_500);
    expect(screen.getByText("20s ago")).toBeInTheDocument();
  });

  it("is always the real time on a render something else caused, never a stale tick", () => {
    const { rerender } = render(<Age at="2026-10-08T02:00:00Z" every={10_000} />);
    vi.setSystemTime(START + 4_000);
    // New data arriving mid-tick must not be dated against a clock 4s behind:
    // that is how "finished in 4s" gets printed for something already done.
    rerender(<Age at="2026-10-08T02:00:04Z" every={10_000} />);
    expect(screen.getByText("now")).toBeInTheDocument();
  });

  it("shares one timer between every reader, and stops it when the last one goes", () => {
    const first = render(<Age at="2026-10-08T01:59:50Z" />);
    const second = render(<Age at="2026-10-08T01:59:50Z" every={1_000} />);
    expect(clockSubscribers()).toBe(2);
    expect(vi.getTimerCount()).toBe(1);
    first.unmount();
    second.unmount();
    expect(clockSubscribers()).toBe(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("does not tick a hidden tab, and catches up when it is shown", () => {
    render(<Age at="2026-10-08T01:59:50Z" every={1_000} />);
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
    advance(5_000);
    expect(screen.getByText("10s ago")).toBeInTheDocument();
    hidden.mockReturnValue(false);
    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(screen.getByText("15s ago")).toBeInTheDocument();
    hidden.mockRestore();
  });
});
