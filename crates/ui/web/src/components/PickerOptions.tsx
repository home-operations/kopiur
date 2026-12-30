import { Check, Search, X } from "lucide-react";
import { type ReactNode, useEffect, useRef, useState } from "react";

/** One choice in a picker. */
export interface PickerOption {
  /** What choosing it sets; unique within the list. */
  value: string;
  /** What it reads as. */
  label: string;
  /** A mark before the label; with neither this nor `initial`, none. */
  icon?: ReactNode;
  /** A letter avatar before the label (namespaces). */
  initial?: string | undefined;
  /** Faint text after the label: a count, a namespace. */
  meta?: ReactNode;
}

/**
 * Where the list's options stand, for a list that is read from the server.
 * Absent is "this is all of them". Without it an empty list cannot tell
 * "still loading" from "the read failed" from "there are none" — three
 * different things to do next, all drawn as the same blank panel.
 */
export type PickerStatus =
  | { state: "loading" }
  | { state: "failed"; what: string; onRetry?: (() => void) | undefined };

/**
 * What typed text and Enter choose, for a picker that decides it itself
 * (`resolveTyped`): a value to take, or a refusal said in the list.
 */
export type TypedAnswer = { take: string; option?: PickerOption } | { refuse: string };

export interface PickerOptionsProps {
  options: readonly PickerOption[];
  /** The values chosen now; empty is nothing chosen. */
  selected: readonly string[];
  /**
   * Called with the value picked (a typed value has no option). In a
   * `multiple` list a pick toggles that value; otherwise it replaces the one.
   */
  onChoose: (value: string, option?: PickerOption) => void;
  /** Several values may be chosen: each pick toggles, and the list stays open. */
  multiple?: boolean | undefined;
  /** Empty the choice; given, a Clear button sits at the top right. */
  onClear?: (() => void) | undefined;
  /**
   * An explicit empty choice listed first — only for a scope that is itself a
   * choice ("all namespaces", with its count). A filter clears instead.
   */
  empty?: { label: string; meta?: ReactNode; initial?: string | undefined } | undefined;
  /** For `empty`: chosen now. */
  emptyChosen?: boolean | undefined;
  /** For `empty`: picked. */
  onEmpty?: (() => void) | undefined;
  /**
   * A filter field over the list, with what it filters ("namespaces"). The
   * filter narrows the loaded options; `onChange` hears what is typed, for a
   * list too long to load whole that asks the server for more.
   */
  search?: { noun: string; onChange?: ((text: string) => void) | undefined } | undefined;
  /** With `search`: offer what was typed when nothing listed has that value. */
  freeform?: boolean | undefined;
  /** Whether the options are still loading, or could not be read. */
  status?: PickerStatus | undefined;
  /**
   * With `search` and `freeform`: decides what typed text chooses, in place
   * of "the exact option, else the only match, else the text". For a field
   * where the only *partial* match must never be taken (a restore's source
   * or destination). `undefined` chooses nothing.
   */
  resolveTyped?:
    | ((typed: string, options: readonly PickerOption[]) => TypedAnswer | undefined)
    | undefined;
}

/**
 * The option that *is* what was typed: its value or label exactly, or — when
 * only one option is spelled that way — whatever its case. `media` must be
 * choosable by typing `media` even though `media-archive` matches too.
 */
function exactMatch(options: readonly PickerOption[], typed: string): PickerOption | undefined {
  if (typed.length === 0) return undefined;
  const exact = options.find((option) => option.value === typed || option.label === typed);
  if (exact !== undefined) return exact;
  const folded = typed.toLowerCase();
  const loose = options.filter((option) => option.label.toLowerCase() === folded);
  return loose.length === 1 ? loose[0] : undefined;
}

const OPTION = ".picker__option";

/**
 * The body of every picker: a filter field (optional) and a Clear button
 * over a list of choices. The namespace switcher, every filter, and every
 * short fixed list in a form (a mode, a kind) open this same list, so a
 * choice looks and behaves one way across the console.
 *
 * Arrow keys move between the choices (down from the filter enters the list);
 * Enter in the filter takes the option that is exactly what was typed, else
 * the only match, else the typed text where allowed — and never submits a
 * surrounding form.
 *
 * A list with nothing to show says why: still loading, could not be read
 * (with a Retry), nothing matches what was typed, or nothing to choose from.
 */
export function PickerOptions({
  options,
  selected,
  onChoose,
  multiple = false,
  onClear,
  empty,
  emptyChosen = false,
  onEmpty,
  search,
  freeform = false,
  status,
  resolveTyped,
}: PickerOptionsProps) {
  const [filter, setFilter] = useState("");
  // Why typed text was not taken (`resolveTyped`), until the text changes.
  const [refusal, setRefusal] = useState<string | undefined>(undefined);
  const needle = filter.trim().toLowerCase();
  const shown =
    search === undefined
      ? options
      : options.filter((option) => option.label.toLowerCase().includes(needle));
  const typed = filter.trim();
  const offerTyped =
    search !== undefined &&
    freeform &&
    typed.length > 0 &&
    !options.some((option) => option.value === typed || option.label === typed);
  // A typed value already chosen is listed like an option, so it can be unticked.
  const chosenUnlisted = selected.filter((value) => !options.some((o) => o.value === value));

  // Arrow keys walk the choices, heard on the whole picker so they work
  // from the filter field too.
  const root = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const node = root.current;
    if (node === null) return undefined;
    const step = (event: KeyboardEvent) => {
      const by = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0;
      if (by === 0) return;
      const buttons = Array.from(node.querySelectorAll<HTMLButtonElement>(OPTION));
      if (buttons.length === 0) return;
      event.preventDefault();
      const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
      const next = at === -1 ? (by > 0 ? 0 : buttons.length - 1) : at + by;
      buttons[Math.max(0, Math.min(buttons.length - 1, next))]?.focus();
    };
    node.addEventListener("keydown", step);
    return () => {
      node.removeEventListener("keydown", step);
    };
  }, []);

  const pick = (value: string, option?: PickerOption) => {
    onChoose(value, option);
    if (multiple) setFilter("");
  };
  /** Take what was typed: by the field's own rule when it has one. */
  const takeTyped = () => {
    if (resolveTyped === undefined) {
      if (offerTyped) pick(typed);
      return;
    }
    const answer = resolveTyped(typed, options);
    if (answer === undefined) return;
    if ("refuse" in answer) setRefusal(answer.refuse);
    else pick(answer.take, answer.option);
  };

  const row = (
    key: string,
    label: string,
    choose: () => void,
    chosen: boolean,
    mark: ReactNode,
    meta: ReactNode,
  ) => (
    <li key={key}>
      <button
        type="button"
        className="picker__option"
        aria-pressed={multiple ? chosen : undefined}
        aria-current={!multiple && chosen ? "true" : undefined}
        onClick={choose}
      >
        {mark}
        <span className="picker__label">{label}</span>
        {meta !== undefined && meta !== null ? <span className="picker__meta">{meta}</span> : null}
        {chosen ? <Check size={14} strokeWidth={2} aria-hidden="true" /> : null}
      </button>
    </li>
  );

  const avatar = (option: PickerOption): ReactNode =>
    option.icon ??
    (option.initial !== undefined ? (
      <span className="picker__avatar" data-initial={option.initial} aria-hidden="true" />
    ) : null);

  const clear =
    onClear !== undefined ? (
      <button
        type="button"
        className="picker__clear"
        disabled={selected.length === 0}
        onClick={() => {
          onClear();
          // The button just disabled itself; focus moves on into the list.
          root.current?.querySelector<HTMLElement>(`input[type=search], ${OPTION}`)?.focus();
        }}
      >
        <X size={12} strokeWidth={2} aria-hidden="true" />
        Clear
      </button>
    ) : null;

  // Why there is nothing listed, when there is not. A failure is said even
  // over options that are showing: they may not be all of them.
  const noun = search?.noun ?? "choices";
  const note =
    status?.state === "failed" ? (
      <p className="picker__summary" role="alert">
        Could not load {noun}. {status.what}{" "}
        {status.onRetry !== undefined ? (
          <button type="button" className="picker__clear" onClick={status.onRetry}>
            Retry
          </button>
        ) : null}
      </p>
    ) : shown.length > 0 ? null : status?.state === "loading" ? (
      <p className="picker__summary" role="status">
        Loading {noun}…
      </p>
    ) : typed.length > 0 ? (
      <p className="picker__summary" role="status">
        No {noun} match “{typed}”.
      </p>
    ) : empty === undefined && chosenUnlisted.length === 0 ? (
      <p className="picker__summary" role="status">
        No {noun} to choose from.
      </p>
    ) : null;

  return (
    <div ref={root} className="picker">
      {search !== undefined || clear !== null ? (
        <div className="picker__head">
          {search !== undefined ? (
            <label className="picker__filter">
              <Search size={14} strokeWidth={2} aria-hidden="true" />
              <input
                type="search"
                aria-label={`Filter ${search.noun}`}
                placeholder={freeform ? "Filter or type a name…" : `Filter ${search.noun}…`}
                value={filter}
                autoComplete="off"
                spellCheck={false}
                onChange={(event) => {
                  setFilter(event.target.value);
                  setRefusal(undefined);
                  search.onChange?.(event.target.value);
                }}
                onKeyDown={(event) => {
                  if (event.key !== "Enter") return;
                  event.preventDefault();
                  if (resolveTyped !== undefined) {
                    takeTyped();
                    return;
                  }
                  const taken =
                    exactMatch(options, typed) ?? (shown.length === 1 ? shown[0] : undefined);
                  if (taken !== undefined) pick(taken.value, taken);
                  else if (offerTyped) pick(typed);
                }}
              />
            </label>
          ) : (
            <span className="picker__summary">
              {selected.length === 0 ? "none chosen" : `${String(selected.length)} chosen`}
            </span>
          )}
          {clear}
        </div>
      ) : null}
      {refusal !== undefined ? (
        <p className="picker__summary" role="alert">
          {refusal}
        </p>
      ) : null}
      {note}
      <ul className="picker__list">
        {empty !== undefined
          ? row(
              "\u0000empty",
              empty.label,
              () => {
                onEmpty?.();
              },
              emptyChosen,
              empty.initial !== undefined ? (
                <span
                  className="picker__avatar picker__avatar--all"
                  data-initial={empty.initial}
                  aria-hidden="true"
                />
              ) : null,
              empty.meta,
            )
          : null}
        {offerTyped ? row("\u0000typed", typed, takeTyped, false, null, "not listed") : null}
        {chosenUnlisted.map((value) =>
          row(
            `\u0000chosen-${value}`,
            value,
            () => {
              pick(value);
            },
            true,
            null,
            "not listed",
          ),
        )}
        {shown.map((option) =>
          row(
            option.value,
            option.label,
            () => {
              pick(option.value, option);
            },
            selected.includes(option.value),
            avatar(option),
            option.meta,
          ),
        )}
      </ul>
    </div>
  );
}
