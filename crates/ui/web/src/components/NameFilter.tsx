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
  /** What the filter is matched against, when that is not a name: "condition or reason". */
  by?: string | undefined;
}

export function NameFilter({ value, onChange, what, delay = 0, by = "name" }: NameFilterProps) {
  const applied = value ?? "";
  const [text, setText] = useState(applied);
  // What the URL said last, and what this field last asked it to say: a
  // change that is neither is somebody else's (Back, "Clear filters", a
  // pasted link), and replaces what was typed. One this field asked for only
  // catches the URL up, and must not take back what has been typed since.
  const [seen, setSeen] = useState(applied);
  const [sent, setSent] = useState(applied);
  const [foreign, setForeign] = useState(0);
  if (seen !== applied) {
    setSeen(applied);
    if (applied !== sent) {
      setSent(applied);
      setText(applied);
      setForeign(foreign + 1);
    }
  }
  const timer = useRef<number | undefined>(undefined);
  // The newest `onChange`, for a timer set under an older render: by the time
  // it fires the page may have moved (another namespace, an opened drawer),
  // and the change must be applied to the page as it is then.
  const latest = useRef(onChange);
  useEffect(() => {
    latest.current = onChange;
  });
  // A change still waiting is dropped when the URL moves under it and when
  // the field goes away (the page was left, the filters were cleared).
  useEffect(
    () => () => {
      window.clearTimeout(timer.current);
    },
    [foreign],
  );
  const apply = (next: string, wait: number) => {
    window.clearTimeout(timer.current);
    const send = () => {
      setSent(next.trim());
      latest.current(next.trim());
    };
    if (wait <= 0) {
      send();
      return;
    }
    timer.current = window.setTimeout(send, wait);
  };
  const id = `${what.replaceAll(" ", "-")}-name-filter`;
  return (
    <div className="search__field name-filter">
      <Search size={14} strokeWidth={2} aria-hidden="true" />
      <label className="visually-hidden" htmlFor={id}>
        Filter {what} by {by}
      </label>
      <input
        id={id}
        type="search"
        value={text}
        placeholder={`Filter by ${by}`}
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
