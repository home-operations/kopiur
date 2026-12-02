import { fireEvent, render, screen } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { type DragHandleOptions, useDragHandle } from "./useDragHandle";

function Handle(props: Partial<DragHandleOptions<number>>) {
  const ref = useRef<HTMLDivElement | null>(null);
  useDragHandle<number>(ref, {
    begin: props.begin ?? ((event) => event.clientX),
    drag: props.drag ?? (() => undefined),
    end: props.end ?? (() => undefined),
    onKey: props.onKey ?? (() => undefined),
    onDoubleClick: props.onDoubleClick,
    markDragging: props.markDragging,
  });
  return <div ref={ref} role="separator" aria-label="grip" aria-valuenow={0} />;
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("useDragHandle", () => {
  it("makes the handle a tab stop", () => {
    render(<Handle />);
    expect(screen.getByRole("separator")).toHaveAttribute("tabindex", "0");
  });

  it("captures the pointer on button 0 only; button 2 is ignored", () => {
    const capture = vi.spyOn(Element.prototype, "setPointerCapture");
    const begin = vi.fn((event: PointerEvent) => event.clientX);
    const drag = vi.fn();
    render(<Handle begin={begin} drag={drag} />);
    const grip = screen.getByRole("separator");

    fireEvent.pointerDown(grip, { button: 2, clientX: 10, pointerId: 1 });
    fireEvent.pointerMove(grip, { clientX: 20, pointerId: 1 });
    expect(capture).not.toHaveBeenCalled();
    expect(begin).not.toHaveBeenCalled();
    expect(drag).not.toHaveBeenCalled();

    fireEvent.pointerDown(grip, { button: 0, clientX: 10, pointerId: 1 });
    fireEvent.pointerMove(grip, { clientX: 20, pointerId: 1 });
    expect(capture).toHaveBeenCalledWith(1);
    expect(drag).toHaveBeenCalledOnce();
    expect(drag.mock.calls[0]?.[1]).toBe(10);
  });

  it.each(["pointerUp", "pointerCancel"] as const)("releases on %s and ends the drag", (kind) => {
    const release = vi.spyOn(Element.prototype, "releasePointerCapture");
    const end = vi.fn();
    const drag = vi.fn();
    render(<Handle end={end} drag={drag} markDragging />);
    const grip = screen.getByRole("separator");
    fireEvent.pointerDown(grip, { button: 0, clientX: 10, pointerId: 7 });
    expect(grip).toHaveAttribute("data-dragging", "true");
    fireEvent[kind](grip, { pointerId: 7 });
    expect(release).toHaveBeenCalledWith(7);
    expect(end).toHaveBeenCalledOnce();
    expect(grip).not.toHaveAttribute("data-dragging");
    // Moves after the drag ended are not drags.
    fireEvent.pointerMove(grip, { clientX: 30, pointerId: 7 });
    expect(drag).not.toHaveBeenCalled();
  });

  it("forwards keydown to onKey and double click to onDoubleClick", () => {
    const onKey = vi.fn();
    const onDoubleClick = vi.fn();
    render(<Handle onKey={onKey} onDoubleClick={onDoubleClick} />);
    const grip = screen.getByRole("separator");
    fireEvent.keyDown(grip, { key: "Home" });
    expect(onKey).toHaveBeenCalledOnce();
    expect((onKey.mock.calls[0]?.[0] as KeyboardEvent).key).toBe("Home");
    fireEvent.doubleClick(grip);
    expect(onDoubleClick).toHaveBeenCalledOnce();
  });

  it("removes its listeners on unmount", () => {
    const onKey = vi.fn();
    const { unmount } = render(<Handle onKey={onKey} />);
    const grip = screen.getByRole("separator");
    const remove = vi.spyOn(grip, "removeEventListener");
    unmount();
    const removed = remove.mock.calls.map(([type]) => type);
    for (const type of [
      "pointerdown",
      "pointermove",
      "pointerup",
      "pointercancel",
      "keydown",
      "dblclick",
    ]) {
      expect(removed).toContain(type);
    }
    fireEvent.keyDown(grip, { key: "End" });
    expect(onKey).not.toHaveBeenCalled();
  });
});
