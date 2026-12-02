import { type DependencyList, type RefObject, useEffect, useLayoutEffect, useRef } from "react";

/**
 * The plumbing every resize handle in the console shares — the drawer's grip,
 * the split pane's gutter, a column header's edge — and nothing else.
 *
 * A handle is a focusable `role="separator"` (the a11y lint's role table does
 * not know it is a widget, so the tab stop is set here). A drag leaves an 8px
 * handle at once, so it captures the pointer on the primary button only,
 * releases it on up or cancel, and the listeners go on the element directly
 * and come off on unmount.
 *
 * What a key or a double click *means* stays with each handle: the design
 * system documents a different contract per handle (side panel: ←/→ and
 * Home/End; split pane: Home/End to either end, double click to half; column:
 * Home or double click back to the declared width), so they pass their own.
 */
export interface DragHandleOptions<S> {
  /** A drag starts (primary button only); returns what the drag measures from. */
  begin: (event: PointerEvent) => S;
  /** The pointer moved during a drag. */
  drag: (event: PointerEvent, start: S) => void;
  /** The drag ended (pointer up or cancelled) — typically where it is saved. */
  end: () => void;
  /** A key pressed on the focused handle. */
  onKey: (event: KeyboardEvent) => void;
  onDoubleClick?: (() => void) | undefined;
  /** Stop the pointerdown reaching ancestors (a header that would sort). */
  stopPropagation?: boolean | undefined;
  /** Set `data-dragging="true"` on the handle while a drag is in progress. */
  markDragging?: boolean | undefined;
}

export function useDragHandle<S>(
  ref: RefObject<HTMLElement | null>,
  options: DragHandleOptions<S>,
  /** When to re-bind the listeners: pass whatever can remount or swap the handle element (e.g. a handle rendered conditionally); callbacks never need listing. */
  deps: DependencyList = [],
): void {
  // The latest callbacks, so the listeners are attached once per `deps` and
  // still see this render's state.
  const latest = useRef(options);
  useLayoutEffect(() => {
    latest.current = options;
  });

  useEffect(() => {
    const node = ref.current;
    if (node === null) return;
    node.tabIndex = 0;
    let start: { value: S } | null = null;
    const onDown = (event: PointerEvent) => {
      if (event.button !== 0) return;
      event.preventDefault();
      if (latest.current.stopPropagation === true) event.stopPropagation();
      start = { value: latest.current.begin(event) };
      node.setPointerCapture(event.pointerId);
      if (latest.current.markDragging === true) node.dataset.dragging = "true";
    };
    const onMove = (event: PointerEvent) => {
      if (start === null) return;
      latest.current.drag(event, start.value);
    };
    const onUp = (event: PointerEvent) => {
      if (start === null) return;
      start = null;
      node.releasePointerCapture(event.pointerId);
      if (latest.current.markDragging === true) delete node.dataset.dragging;
      latest.current.end();
    };
    const onKey = (event: KeyboardEvent) => {
      latest.current.onKey(event);
    };
    const onDouble = () => {
      latest.current.onDoubleClick?.();
    };
    node.addEventListener("pointerdown", onDown);
    node.addEventListener("pointermove", onMove);
    node.addEventListener("pointerup", onUp);
    node.addEventListener("pointercancel", onUp);
    node.addEventListener("keydown", onKey);
    node.addEventListener("dblclick", onDouble);
    return () => {
      node.removeEventListener("pointerdown", onDown);
      node.removeEventListener("pointermove", onMove);
      node.removeEventListener("pointerup", onUp);
      node.removeEventListener("pointercancel", onUp);
      node.removeEventListener("keydown", onKey);
      node.removeEventListener("dblclick", onDouble);
    };
    // The caller decides when the handle element itself may have changed.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
}
