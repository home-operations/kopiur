import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { formatTimestamp } from "../util/format";
import { RelativeTime } from "./RelativeTime";

const AT = "2026-09-08T11:55:00Z";
const NOW = new Date("2026-09-08T12:00:00Z");

describe("RelativeTime", () => {
  it("renders a <time> relative to the passed now, titled with the local instant", () => {
    render(<RelativeTime at={AT} now={NOW} absent="never" />);
    const time = screen.getByText("5m ago");
    expect(time.tagName).toBe("TIME");
    expect(time).toHaveAttribute("datetime", AT);
    expect(time).toHaveAttribute("title", formatTimestamp(AT));
    expect(time.getAttribute("title")).not.toBe(AT);
  });

  it("carries the caller's class onto the <time>", () => {
    render(<RelativeTime at={AT} now={NOW} absent={null} className="attention-row__at" />);
    expect(screen.getByText("5m ago")).toHaveClass("attention-row__at");
  });

  it.each([null, undefined, ""])("renders the given absence and no <time> for %j", (at) => {
    const { container } = render(
      <RelativeTime at={at} now={NOW} absent={<span className="worded">never fired</span>} />,
    );
    expect(screen.getByText("never fired")).toHaveClass("worded");
    expect(container.querySelector("time")).toBeNull();
  });
});
