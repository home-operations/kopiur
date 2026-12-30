import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { useBoardScroll } from "./useBoardScroll";

/** A board 600px wide over a canvas of 1400, with one plate on it. */
function Board({ onOpen }: { onOpen: () => void }) {
  const { setBoard, overflow, panning, handlers } = useBoardScroll(1400);
  return (
    <div
      ref={setBoard}
      data-testid="board"
      data-overflow={overflow}
      data-panning={panning ? "true" : undefined}
      {...handlers}
    >
      <a
        href="#plate"
        draggable={false}
        onClick={(event) => {
          event.preventDefault();
          onOpen();
        }}
      >
        plate
      </a>
    </div>
  );
}

const capture = vi.fn();
const release = vi.fn();

function mount() {
  const onOpen = vi.fn();
  render(<Board onOpen={onOpen} />);
  const board = screen.getByTestId("board");
  fireEvent.scroll(board);
  return { board, plate: screen.getByRole("link", { name: "plate" }), onOpen };
}

const at = (clientX: number, buttons = 1) => ({
  pointerId: 7,
  pointerType: "mouse",
  button: 0,
  buttons,
  clientX,
});

beforeEach(() => {
  capture.mockReset();
  release.mockReset();
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, "scrollWidth", "get").mockReturnValue(1400);
  // jsdom implements neither.
  Object.assign(HTMLElement.prototype, {
    setPointerCapture: capture,
    releasePointerCapture: release,
    hasPointerCapture: () => true,
  });
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("useBoardScroll", () => {
  it("pans with a drag that starts on a plate, holds the pointer, and does not open the plate", () => {
    const { board, plate, onOpen } = mount();
    fireEvent.pointerDown(plate, at(300));
    // Not a drag yet: a press that barely moves is still a click.
    fireEvent.pointerMove(plate, at(298));
    expect(capture).not.toHaveBeenCalled();
    fireEvent.pointerMove(plate, at(200));
    // The pointer is the board's from here, wherever it goes.
    expect(capture).toHaveBeenCalledWith(7);
    expect(board).toHaveAttribute("data-panning", "true");
    expect(board.scrollLeft).toBe(100);
    fireEvent.pointerUp(plate, at(200, 0));
    fireEvent.click(plate);
    expect(onOpen).not.toHaveBeenCalled();
    expect(board).not.toHaveAttribute("data-panning");
  });

  it("opens a plate on a press that did not move", () => {
    const { plate, onOpen } = mount();
    fireEvent.pointerDown(plate, at(300));
    fireEvent.pointerUp(plate, at(300, 0));
    fireEvent.click(plate);
    expect(onOpen).toHaveBeenCalledTimes(1);
  });

  it("forgets a pan that was cancelled, so a later Enter on a plate still opens it", () => {
    const { board, plate, onOpen } = mount();
    fireEvent.pointerDown(plate, at(300));
    fireEvent.pointerMove(plate, at(200));
    fireEvent.pointerCancel(board, at(200, 0));
    expect(board).not.toHaveAttribute("data-panning");
    // Enter on a focused link is a click with no press before it.
    fireEvent.click(plate);
    expect(onOpen).toHaveBeenCalledTimes(1);
  });

  it("forgets a pan released outside the board, where no click follows", async () => {
    const { board, plate, onOpen } = mount();
    fireEvent.pointerDown(plate, at(300));
    fireEvent.pointerMove(plate, at(200));
    // Released elsewhere: the board hears the capture go, and never a click.
    fireEvent.lostPointerCapture(board, at(200, 0));
    await new Promise((resolve) => setTimeout(resolve, 0));
    fireEvent.click(plate);
    expect(onOpen).toHaveBeenCalledTimes(1);
  });

  it("swallows only the click that ends the pan, not the next one", async () => {
    const { plate, onOpen } = mount();
    fireEvent.pointerDown(plate, at(300));
    fireEvent.pointerMove(plate, at(200));
    fireEvent.pointerUp(plate, at(200, 0));
    // No click followed (the release landed on nothing clickable).
    await new Promise((resolve) => setTimeout(resolve, 0));
    fireEvent.click(plate);
    expect(onOpen).toHaveBeenCalledTimes(1);
  });

  it("leaves a touch alone: the box scrolls natively", () => {
    const { board, plate } = mount();
    fireEvent.pointerDown(plate, { ...at(300), pointerType: "touch" });
    fireEvent.pointerMove(plate, { ...at(200), pointerType: "touch" });
    expect(capture).not.toHaveBeenCalled();
    expect(board.scrollLeft).toBe(0);
  });
});
