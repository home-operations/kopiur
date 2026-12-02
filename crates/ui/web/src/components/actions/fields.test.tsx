import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { describe, expect, it } from "vitest";

import { type PinAnswer, PinChoice } from "./fields";

function Harness() {
  const [value, setValue] = useState<PinAnswer>("");
  return <PinChoice value={value} onChange={setValue} />;
}

describe("PinChoice", () => {
  it("starts with neither radio checked", () => {
    render(<Harness />);
    for (const radio of screen.getAllByRole("radio")) {
      expect(radio).not.toBeChecked();
    }
  });

  it("marks no answer as destructive: pinning keeps data", () => {
    const { container } = render(<Harness />);
    for (const label of container.querySelectorAll("label")) {
      expect(label).not.toHaveAttribute("data-danger");
    }
  });

  it("gives two mounted copies distinct input ids", () => {
    const { container } = render(
      <>
        <Harness />
        <Harness />
      </>,
    );
    const ids = [...container.querySelectorAll("input")].map((input) => input.id);
    expect(ids).toHaveLength(4);
    expect(new Set(ids).size).toBe(4);
  });

  it("names the wire field in the pin answer, and reports the choice", async () => {
    const user = userEvent.setup();
    render(<Harness />);
    const pin = screen.getByRole("radio", { name: /Pin it/ });
    expect(pin.closest("label")).toHaveTextContent("spec.pin: true");
    expect(pin.closest("label")).toHaveTextContent("until someone unpins or deletes it");
    await user.click(pin);
    expect(pin).toBeChecked();
    expect(screen.getByRole("radio", { name: /Prune it/ })).not.toBeChecked();
  });
});
