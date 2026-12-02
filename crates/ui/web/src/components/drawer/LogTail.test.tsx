import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { LogTail } from "./LogTail";

describe("LogTail", () => {
  it("renders the lines joined by newlines and says the server redacted them", () => {
    render(<LogTail lines={["uploading /data", "done"]} emptyNote="nothing" />);
    const pre = screen.getByLabelText("Last lines of the mover log");
    expect(pre.tagName).toBe("PRE");
    expect(pre.textContent).toBe("uploading /data\ndone");
    expect(screen.getByRole("region", { name: "Log tail" })).toHaveTextContent(
      "redacted by the server",
    );
  });

  it("words an empty tail with the caller's note and draws no block", () => {
    const { container } = render(<LogTail lines={[]} emptyNote="The mover wrote nothing." />);
    expect(screen.getByText("The mover wrote nothing.")).toBeInTheDocument();
    expect(container.querySelector("pre")).toBeNull();
  });
});
