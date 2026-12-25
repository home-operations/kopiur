import { fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { describe, expect, it, vi } from "vitest";

import { Popover } from "./Popover";
import { SidePanel } from "./SidePanel";

/** A press and release on the same element, as a real click delivers them. */
function click(node: Element): void {
  fireEvent.mouseDown(node);
  fireEvent.mouseUp(node);
  fireEvent.click(node);
}

function WithQuestion({ onClose }: { onClose: () => void }) {
  const [open, setOpen] = useState(true);
  return (
    <SidePanel label="app-data" onClose={onClose}>
      <p>some text to select</p>
      <Popover
        label="Snapshot now"
        open={open}
        onOpenChange={setOpen}
        trigger={(props) => (
          <button type="button" {...props}>
            Snapshot now
          </button>
        )}
      >
        <button type="button">Take the snapshot</button>
      </Popover>
    </SidePanel>
  );
}

describe("SidePanel — a click outside it", () => {
  it("closes on a press and release on the backdrop", () => {
    const onClose = vi.fn();
    render(
      <SidePanel label="app-data" onClose={onClose}>
        body
      </SidePanel>,
    );
    // The backdrop is the dialog element itself; anything inside is deeper.
    click(screen.getByRole("dialog", { name: "app-data" }));
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("stays open when a text selection that began inside is released outside", () => {
    const onClose = vi.fn();
    render(
      <SidePanel label="app-data" onClose={onClose}>
        <p>some text to select</p>
      </SidePanel>,
    );
    const dialog = screen.getByRole("dialog", { name: "app-data" });
    // A drag: pressed on the text, released over the backdrop. The browser
    // then delivers `click` to their common ancestor — the dialog.
    fireEvent.mouseDown(screen.getByText("some text to select"));
    fireEvent.mouseUp(dialog);
    fireEvent.click(dialog);
    expect(onClose).not.toHaveBeenCalled();
  });

  it("stays open when a press on the backdrop is released inside", () => {
    const onClose = vi.fn();
    render(
      <SidePanel label="app-data" onClose={onClose}>
        <p>some text to select</p>
      </SidePanel>,
    );
    const dialog = screen.getByRole("dialog", { name: "app-data" });
    fireEvent.mouseDown(dialog);
    fireEvent.mouseUp(screen.getByText("some text to select"));
    // Common ancestor again; but the press was not a click on the backdrop.
    fireEvent.click(screen.getByText("some text to select"));
    expect(onClose).not.toHaveBeenCalled();
  });

  it("spends a click on dismissing an open question, and closes on the next", () => {
    const onClose = vi.fn();
    render(<WithQuestion onClose={onClose} />);
    const dialog = screen.getByRole("dialog", { name: "app-data" });
    expect(screen.getByRole("dialog", { name: "Snapshot now" })).toBeInTheDocument();
    click(dialog);
    // The question went; the drawer — and whatever was typed into it — did not.
    expect(screen.queryByRole("dialog", { name: "Snapshot now" })).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    click(dialog);
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("forgets a press once it is over: a later stray click on the backdrop does not close", () => {
    const onClose = vi.fn();
    render(
      <SidePanel label="app-data" onClose={onClose}>
        <p>some text to select</p>
      </SidePanel>,
    );
    const dialog = screen.getByRole("dialog", { name: "app-data" });
    click(dialog);
    expect(onClose).toHaveBeenCalledOnce();
    fireEvent.mouseDown(screen.getByText("some text to select"));
    fireEvent.click(dialog);
    expect(onClose).toHaveBeenCalledOnce();
  });
});
