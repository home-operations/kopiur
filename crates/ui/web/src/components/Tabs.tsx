import { type KeyboardEvent, type ReactNode, useEffect, useId, useRef, useState } from "react";

import { type TabsOverflow, revealScrollLeft, tabsOverflow } from "./tabsScroll";

/** How far past a faded edge a revealed tab sits (the fade's own width). */
const REVEAL_MARGIN = 40;

/** One tab: its id, the word on it, an optional count, and what it shows. */
export interface TabSpec {
  id: string;
  label: string;
  count?: number | undefined;
  render: () => ReactNode;
}

export interface TabsProps {
  /** Names the tab list: "About this repository". */
  label: string;
  tabs: readonly TabSpec[];
  /** The selected tab's id; one this list does not have selects the first. */
  selected: string;
  onSelect: (id: string) => void;
}

/**
 * A row of tabs over one panel.
 *
 * The tab list is a single tab stop: the selected tab is in the tab order,
 * the others are reached with ← and → (wrapping) and Home / End, which select
 * as they move. Only the selected panel is mounted, so a tab whose content
 * reads something reads it when it is opened and not before.
 *
 * A list wider than its panel scrolls sideways; the edge with tabs beyond it
 * fades (`data-overflow`), so a cut-off name reads as "more this way", and
 * the selected tab is scrolled fully into view whenever it changes.
 */
export function Tabs({ label, tabs, selected, onSelect }: TabsProps) {
  const base = useId();
  const buttons = useRef(new Map<string, HTMLButtonElement>());
  const list = useRef<HTMLDivElement>(null);
  const [overflow, setOverflow] = useState<TabsOverflow>("none");
  const current = tabs.find((tab) => tab.id === selected) ?? tabs[0];
  const currentId = current?.id;

  useEffect(() => {
    const node = list.current;
    if (node === null) return undefined;
    const update = () => {
      setOverflow(tabsOverflow(node.scrollLeft, node.clientWidth, node.scrollWidth));
    };
    update();
    node.addEventListener("scroll", update, { passive: true });
    const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(update);
    observer?.observe(node);
    return () => {
      node.removeEventListener("scroll", update);
      observer?.disconnect();
    };
  }, []);

  useEffect(() => {
    const node = list.current;
    const tab = currentId === undefined ? undefined : buttons.current.get(currentId);
    if (node === null || tab === undefined) return;
    const next = revealScrollLeft(
      node.scrollLeft,
      node.clientWidth,
      tab.offsetLeft,
      tab.offsetWidth,
      REVEAL_MARGIN,
    );
    if (next !== null) node.scrollLeft = next;
  }, [currentId]);

  if (current === undefined) return null;

  const tabId = (id: string) => `${base}-tab-${id}`;
  const panelId = (id: string) => `${base}-panel-${id}`;

  const move = (event: KeyboardEvent<HTMLButtonElement>) => {
    const index = tabs.findIndex((tab) => tab.id === current.id);
    const target =
      event.key === "ArrowRight"
        ? tabs[(index + 1) % tabs.length]
        : event.key === "ArrowLeft"
          ? tabs[(index - 1 + tabs.length) % tabs.length]
          : event.key === "Home"
            ? tabs[0]
            : event.key === "End"
              ? tabs[tabs.length - 1]
              : undefined;
    if (target === undefined) return;
    event.preventDefault();
    onSelect(target.id);
    buttons.current.get(target.id)?.focus();
  };

  return (
    <div className="tabs">
      <div className="tabs__bar">
        <div
          ref={list}
          className="tabs__list"
          role="tablist"
          aria-label={label}
          data-overflow={overflow === "none" ? undefined : overflow}
        >
          {tabs.map((tab) => {
            const on = tab.id === current.id;
            return (
              <button
                key={tab.id}
                ref={(node) => {
                  if (node === null) buttons.current.delete(tab.id);
                  else buttons.current.set(tab.id, node);
                }}
                type="button"
                role="tab"
                id={tabId(tab.id)}
                className="tabs__tab"
                aria-selected={on}
                aria-controls={panelId(tab.id)}
                tabIndex={on ? 0 : -1}
                onKeyDown={move}
                onClick={() => {
                  onSelect(tab.id);
                }}
              >
                {tab.label}
                {tab.count !== undefined ? (
                  <>
                    {" "}
                    <span className="tabs__count">{tab.count}</span>
                  </>
                ) : null}
              </button>
            );
          })}
        </div>
      </div>
      <div
        className="tabs__panel"
        role="tabpanel"
        id={panelId(current.id)}
        aria-labelledby={tabId(current.id)}
        tabIndex={0}
      >
        {current.render()}
      </div>
    </div>
  );
}
