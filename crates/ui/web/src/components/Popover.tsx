import {
  type CSSProperties,
  type ReactNode,
  type Ref,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";

import { type FixedPlace, placeFixed, shiftIntoView } from "./popoverPlace";

/** What the trigger must carry so the popover can open, close and be found. */
export interface PopoverTriggerProps {
  ref: Ref<HTMLButtonElement>;
  "aria-expanded": boolean;
  "aria-haspopup": "dialog";
  "aria-controls": string | undefined;
  onClick: () => void;
}

export interface PopoverProps {
  /** The panel's accessible name. */
  label: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** The button that opens it, handed the props it needs. */
  trigger: (props: PopoverTriggerProps) => ReactNode;
  /** Which edge of the trigger the panel lines up with. */
  align?: "start" | "end" | undefined;
  /** Below the trigger, or above it (a trigger at the bottom of something). */
  side?: "bottom" | "top" | undefined;
  /**
   * `absolute` (the default) hangs off the trigger in the page's flow.
   * `fixed` pins it to where the trigger is on screen, following it as the
   * page scrolls — for a trigger inside a box that clips, such as a table's
   * scrolling card.
   */
  strategy?: "absolute" | "fixed" | undefined;
  /** Extra classes on the panel. */
  className?: string | undefined;
  /** `data-*` attributes on the panel (a state the content styles by). */
  panelData?: Readonly<Record<`data-${string}`, string | undefined>> | undefined;
  /** Where focus goes on opening (a selector inside the panel); the first control otherwise. */
  initialFocus?: string | undefined;
  /** Escape goes here first; return true to keep it (and stay open). */
  onEscape?: (() => boolean) | undefined;
  /** The content, or a function of `close` (closes and refocuses the trigger). */
  children: ReactNode | ((close: () => void) => ReactNode);
}

const px = (value: number | undefined): string | undefined =>
  value === undefined ? undefined : `${String(value)}px`;

function samePlace(a: FixedPlace | null, b: FixedPlace): boolean {
  return (
    a !== null &&
    a.side === b.side &&
    a.top === b.top &&
    a.bottom === b.bottom &&
    a.left === b.left &&
    a.right === b.right &&
    a.maxHeight === b.maxHeight
  );
}

const FOCUSABLE =
  'input:not([disabled]), select:not([disabled]), textarea:not([disabled]), button:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])';

/**
 * A panel anchored to the button that opened it — options for an action, a
 * menu of a table's columns — floating over the page just below the button.
 *
 * Not modal: the page stays live, focus moves into the panel when it opens
 * (to its first control that can take it), and it goes away the way a menu
 * does — Escape closes it and puts focus back on the button, a click
 * anywhere else closes it where you clicked, a second click on the button
 * closes it. It hangs below its trigger or above it (`side`), and inside a
 * box that clips — a table's scrolling card — it pins itself to the trigger
 * on screen instead (`strategy="fixed"`). Content that needs Escape for itself (cancelling a drag) can
 * keep it with `onEscape`.
 *
 * It stays inside the viewport (`popoverPlace.ts`). A pinned panel opens on
 * the other side of its trigger when only that side has room, is capped to
 * the room there and scrolls inside itself when neither does, and is slid
 * back from a screen edge; a panel in the page's flow is slid sideways the
 * same way.
 */
export function Popover({
  label,
  open,
  onOpenChange,
  trigger,
  align = "start",
  side = "bottom",
  strategy = "absolute",
  className,
  panelData,
  initialFocus,
  onEscape,
  children,
}: PopoverProps) {
  const [button, setButton] = useState<HTMLButtonElement | null>(null);
  const panel = useRef<HTMLDivElement | null>(null);
  const root = useRef<HTMLDivElement | null>(null);
  const panelId = useId();
  const escape = useRef(onEscape);
  const change = useRef(onOpenChange);
  useEffect(() => {
    escape.current = onEscape;
    change.current = onOpenChange;
  });

  // Where a fixed panel sits: measured from the trigger and its own size,
  // again on every scroll (of anything), on resize, and when its content
  // changes size (a list that arrives after it opened) while open.
  const [place, setPlace] = useState<FixedPlace | null>(null);
  useLayoutEffect(() => {
    if (!open || strategy !== "fixed" || button === null) return undefined;
    const measure = () => {
      const node = panel.current;
      const box = node?.getBoundingClientRect();
      const next = placeFixed({
        trigger: button.getBoundingClientRect(),
        panel: {
          width: box?.width ?? 0,
          // Its natural height, even while capped and scrolling.
          height:
            node === null || box === undefined
              ? 0
              : Math.max(box.height, node.scrollHeight + node.offsetHeight - node.clientHeight),
        },
        viewport: { width: window.innerWidth, height: window.innerHeight },
        side,
        align,
      });
      setPlace((current) => (samePlace(current, next) ? current : next));
    };
    measure();
    window.addEventListener("scroll", measure, true);
    window.addEventListener("resize", measure);
    const resized = typeof ResizeObserver === "function" ? new ResizeObserver(measure) : null;
    if (panel.current !== null) resized?.observe(panel.current);
    return () => {
      window.removeEventListener("scroll", measure, true);
      window.removeEventListener("resize", measure);
      resized?.disconnect();
    };
  }, [open, strategy, button, side, align]);

  // A panel in the page's flow is slid sideways when it would hang off the
  // screen. Measured against where it would sit unshifted.
  const [shift, setShift] = useState(0);
  const shifted = useRef(0);
  useLayoutEffect(() => {
    if (!open || strategy !== "absolute") return undefined;
    const measure = () => {
      const box = panel.current?.getBoundingClientRect();
      // No box: not laid out (or a test, where nothing is).
      if (box === undefined || box.width === 0) return;
      const next = shiftIntoView(
        { left: box.left - shifted.current, right: box.right - shifted.current },
        window.innerWidth,
      );
      if (next !== shifted.current) {
        shifted.current = next;
        setShift(next);
      }
    };
    measure();
    window.addEventListener("resize", measure);
    return () => {
      window.removeEventListener("resize", measure);
    };
  }, [open, strategy]);

  const close = () => {
    onOpenChange(false);
    button?.focus();
  };

  useEffect(() => {
    if (!open) return undefined;
    const first =
      (initialFocus !== undefined
        ? panel.current?.querySelector<HTMLElement>(initialFocus)
        : undefined) ?? panel.current?.querySelector<HTMLElement>(FOCUSABLE);
    first?.focus();
    // Whether the last press landed in the panel: a click on its prose takes
    // focus off its controls (see `onStrayKey`).
    let pressedInside = false;
    const onPointer = (event: MouseEvent) => {
      const target = event.target as Node;
      pressedInside = panel.current?.contains(target) === true;
      if (!pressedInside && button?.contains(target) !== true) {
        change.current(false);
      }
    };
    // Escape is heard on the popover itself, on its way out to the page, and
    // taken there: a popover inside a drawer answers it, and the drawer —
    // which ignores a key already handled — stays open.
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      if (escape.current?.() === true) return;
      change.current(false);
      button?.focus();
    };
    const node = root.current;
    // The same key when focus is no longer in the popover at all. Clicking the
    // popover's own text — reading the question — leaves nothing focusable
    // under the pointer, so focus falls back to whatever holds the popover (a
    // drawer), and Escape would then be heard there and close *that*. Taken
    // on the document, on the way down, before anything else hears it. An
    // inner popover open inside this one takes it instead.
    const onStrayKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || !pressedInside) return;
      if (event.target instanceof Node && node?.contains(event.target) === true) return;
      if (panel.current?.querySelector(".popover__panel") != null) return;
      onKey(event);
    };
    document.addEventListener("mousedown", onPointer);
    document.addEventListener("keydown", onStrayKey, true);
    node?.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onPointer);
      document.removeEventListener("keydown", onStrayKey, true);
      node?.removeEventListener("keydown", onKey);
    };
  }, [open, button, initialFocus]);

  return (
    <div ref={root} className="popover">
      {trigger({
        ref: setButton,
        "aria-expanded": open,
        "aria-haspopup": "dialog",
        "aria-controls": open ? panelId : undefined,
        onClick: () => {
          onOpenChange(!open);
        },
      })}
      {open ? (
        <div
          id={panelId}
          ref={panel}
          className={["popover__panel", className].filter(Boolean).join(" ")}
          role="dialog"
          aria-label={label}
          data-align={align}
          data-side={strategy === "fixed" && place !== null ? place.side : side}
          data-strategy={strategy}
          style={panelStyle(strategy, place, shift)}
          {...panelData}
        >
          {typeof children === "function" ? children(close) : children}
        </div>
      ) : null}
    </div>
  );
}

/** The inline style that places the panel; nothing for one sitting where the stylesheet puts it. */
function panelStyle(
  strategy: "absolute" | "fixed",
  place: FixedPlace | null,
  shift: number,
): CSSProperties | undefined {
  if (strategy === "absolute") {
    return shift === 0 ? undefined : { translate: `${String(shift)}px 0` };
  }
  if (place === null) {
    // Rendered once unseen, to be measured.
    return { position: "fixed", visibility: "hidden" };
  }
  return {
    position: "fixed",
    top: px(place.top),
    bottom: px(place.bottom),
    left: px(place.left),
    right: px(place.right),
    ...(place.maxHeight !== undefined
      ? { maxHeight: px(place.maxHeight), overflowY: "auto" as const }
      : {}),
  };
}
