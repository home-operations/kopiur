import { Search, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";

/**
 * The name filter at the start of a list's toolbar: a search field whose
 * value is the page's `?q=`.
 *
 * The field holds what is being typed; the URL holds what is applied. They
 * are the same on a list filtered in the browser (`delay` 0). On Snapshots the
 * server does the matching, so a change is applied once typing pauses — one
 * request per word rather than one per letter. A value that changes under the
 * field (Back, "Clear filter", a pasted link) replaces what was typed.
 */
export interface NameFilterProps {
  /** The applied filter: the page's `?q=`. */
  value: string | undefined;
  /** Apply a filter; an empty string clears it. */
  onChange: (next: string) => void;
  /** What is being filtered, for the field's name: "repositories". */
  what: string;
  /** How long typing must pause before a change is applied, in ms. */
  delay?: number | undefined;
}

export function NameFilter({ value, onChange, what, delay = 0 }: NameFilterProps) {
  const applied = value ?? "";
  const [text, setText] = useState(applied);
  // What the URL said last, to tell its change from the reader's typing.
  const [seen, setSeen] = useState(applied);
  if (seen !== applied) {
    setSeen(applied);
    // The URL caught up with the field, or moved on its own; while a change
    // is still waiting to be applied the field keeps what was typed.
    if (text.trim() !== applied) setText(applied);
  }
  const timer = useRef<number | undefined>(undefined);
  useEffect(
    () => () => {
      window.clearTimeout(timer.current);
    },
    [],
  );
  const apply = (next: string, wait: number) => {
    window.clearTimeout(timer.current);
    if (wait <= 0) {
      onChange(next.trim());
      return;
    }
    timer.current = window.setTimeout(() => {
      onChange(next.trim());
    }, wait);
  };
  const id = `${what.replaceAll(" ", "-")}-name-filter`;
  return (
    <div className="search__field name-filter">
      <Search size={14} strokeWidth={2} aria-hidden="true" />
      <label className="visually-hidden" htmlFor={id}>
        Filter {what} by name
      </label>
      <input
        id={id}
        type="search"
        value={text}
        placeholder="Filter by name"
        autoComplete="off"
        spellCheck={false}
        onChange={(event) => {
          setText(event.target.value);
          apply(event.target.value, delay);
        }}
        onKeyDown={(event) => {
          // Enter applies at once; Escape empties a field that holds something.
          if (event.key === "Enter") apply(text, 0);
          if (event.key === "Escape" && text.length > 0) {
            event.preventDefault();
            setText("");
            apply("", 0);
          }
        }}
      />
      {text.length > 0 ? (
        <button
          type="button"
          className="name-filter__clear"
          aria-label="Clear the name filter"
          onClick={() => {
            setText("");
            apply("", 0);
          }}
        >
          <X size={14} strokeWidth={2} aria-hidden="true" />
        </button>
      ) : null}
    </div>
  );
}
