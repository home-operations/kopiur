import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import type { FailureView } from "../../api/types";
import { FailureFinding } from "./FailureFinding";

const RETRY = { yes: "Run it again.", no: "Fix the cause first." };

function mount(failure: FailureView) {
  render(<FailureFinding failure={failure} retryFix={RETRY} />);
  return screen.getByRole("region", { name: "Why it failed" });
}

describe("FailureFinding maps op/exit/retry to the chosen slots", () => {
  it("puts op in why, the exit code in meta, and a recommended retry on the fix plate", () => {
    const region = mount({
      kopiaErrorClass: "RepositoryUnreachable",
      message: "dial tcp: i/o timeout",
      op: "snapshot",
      exitCode: 2,
      retryRecommended: true,
    });
    expect(screen.getByRole("article", { name: "RepositoryUnreachable" })).toBeInTheDocument();
    expect(region.querySelector(".finding__what")).toHaveTextContent("dial tcp: i/o timeout");
    expect(region.querySelector(".finding__why")).toHaveTextContent(
      "The snapshot step of the mover Job is what failed.",
    );
    expect(region.querySelector(".fix-plate")).toHaveTextContent("Run it again.");
    expect(region.querySelector(".finding__meta")).toHaveTextContent("mover exit code 2");
  });

  it("puts the not-worth-retrying words on the fix plate", () => {
    const region = mount({ retryRecommended: false });
    expect(region.querySelector(".fix-plate")).toHaveTextContent("Fix the cause first.");
  });

  it("draws no fix, why or meta for an unclassified failure, and words a missing message", () => {
    const region = mount({ retryRecommended: null, op: null, exitCode: null });
    expect(region.querySelector(".fix-plate")).toBeNull();
    expect(region.querySelector(".finding__why")).toBeNull();
    expect(region.querySelector(".finding__meta")).toBeNull();
    expect(screen.getByRole("article", { name: "Failure" })).toHaveTextContent(
      "The operator recorded a failure with no message.",
    );
  });
});
