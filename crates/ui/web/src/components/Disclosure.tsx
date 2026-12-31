import { ChevronRight } from "lucide-react";
import { type ReactNode, useId, useState } from "react";

export interface DisclosureProps {
  /** The words on the button: what is behind it. */
  label: string;
  /** A few muted words beside the label, such as what the section holds now. */
  summary?: ReactNode;
  /** Controlled open state; omit both and the section keeps its own, starting closed. */
  open?: boolean | undefined;
  onOpenChange?: ((open: boolean) => void) | undefined;
  children: ReactNode;
}

/**
 * A section that starts closed: a quiet button naming what is behind it, and
 * the content under it once opened. For what is rarely needed (a form's
 * advanced fields) or costs a read (a chart's history) — never for something
 * the reader must see to act safely.
 *
 * The content is mounted only while open, so whatever it reads is read when
 * it is asked for and not before. The owner may hold it open (`open`), which
 * is how a form shows a field with an error that would otherwise be hidden.
 */
export function Disclosure({ label, summary, open, onOpenChange, children }: DisclosureProps) {
  const id = useId();
  const [own, setOwn] = useState(false);
  const isOpen = open ?? own;
  return (
    <div className="disclosure" data-open={isOpen ? "true" : undefined}>
      <button
        type="button"
        className="disclosure__toggle"
        aria-expanded={isOpen}
        aria-controls={isOpen ? id : undefined}
        onClick={() => {
          if (open === undefined) setOwn(!isOpen);
          onOpenChange?.(!isOpen);
        }}
      >
        <ChevronRight
          className="disclosure__chevron"
          size={14}
          strokeWidth={2}
          aria-hidden="true"
        />
        {label}
        {summary !== undefined && summary !== null ? (
          <span className="disclosure__summary">{summary}</span>
        ) : null}
      </button>
      {isOpen ? (
        <div className="disclosure__body" id={id} role="group" aria-label={label}>
          {children}
        </div>
      ) : null}
    </div>
  );
}
