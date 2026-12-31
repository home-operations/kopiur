import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { KindChip, KindGlyph, KindName } from "./KindMark";

describe("KindGlyph", () => {
  it("is a decorative glyph that says which kind it is without a colour of its own", () => {
    const { container } = render(<KindGlyph kind="snapshotPolicy" />);
    const glyph = container.querySelector(".kind-glyph");
    expect(glyph).toHaveAttribute("aria-hidden", "true");
    expect(glyph).toHaveAttribute("data-kind", "snapshot-policy");
    expect(glyph?.querySelector("svg")).not.toBeNull();
  });

  it("is still exported under its former name, for the side panel", () => {
    expect(KindChip).toBe(KindGlyph);
  });
});

describe("KindName", () => {
  it("says the CRD kind, and keeps the label-strip hook older screens' tests read", () => {
    const { getByText } = render(<KindName kind="snapshotPolicy" />);
    const name = getByText("SnapshotPolicy");
    expect(name).toHaveClass("kind-name", "label-strip__kind");
  });
});
