import type { ObjectKind } from "../api/types";
import { EMPTY_CELL } from "../util/format";
import { LampBadge } from "./HealthBadge";
import { InspectLink } from "./InspectLink";
import type { Lamp } from "./health";
import { KindGlyph } from "./KindMark";
import { KIND_META, parseRef } from "./kind";

export interface ObjectRefProps {
  kind: ObjectKind;
  name: string;
  namespace?: string | undefined;
  /** The namespace the reference sits in; the target's is shown only when it differs. */
  contextNamespace?: string | undefined;
  /** The target's own state. Omitted when unknown — a state is never guessed. */
  health?: Lamp | undefined;
  /**
   * Show the kind's word beside its glyph — where references of several
   * kinds sit together (search results, a relationship list). Elsewhere the
   * surrounding label ("Writes into", a column header) already says it, and
   * the word is kept for assistive technology only.
   */
  showKind?: boolean | undefined;
  /** Called when the reference is followed (a popover closing behind it). */
  onOpen?: (() => void) | undefined;
}

/**
 * One object naming another, as a plain link: the target's kind glyph, its
 * name, and its live state when that is known. Every kind is a link: it opens
 * the target in the resource drawer over the page you are on, whether or not
 * the kind has a page of its own.
 */
export function ObjectRef({
  kind,
  name,
  namespace,
  contextNamespace,
  health,
  showKind = false,
  onOpen,
}: ObjectRefProps) {
  const meta = KIND_META[kind];
  const showNamespace =
    namespace !== undefined && namespace.length > 0 && namespace !== contextNamespace;
  const body = (
    <>
      <KindGlyph kind={kind} />
      <span className={showKind ? "kind-name" : "visually-hidden"}>{meta.label} </span>
      <code className="ref__name">
        {showNamespace ? <span className="ref__ns">{namespace}/</span> : null}
        {name}
      </code>
      {health !== undefined ? <LampBadge lamp={health} /> : null}
    </>
  );
  return (
    <InspectLink
      className="ref"
      data-kind={meta.slug}
      target={{ kind, name, namespace }}
      onClick={onOpen}
    >
      {body}
    </InspectLink>
  );
}

/**
 * A wire reference string (`Repository/media/nas`) as an {@link ObjectRef};
 * anything that is not a kopiur kind stays plain mono
 * text, exactly as the server sent it.
 */
export function WireRef({
  value,
  contextNamespace,
  health,
}: {
  value: string | null | undefined;
  contextNamespace?: string | undefined;
  /** The target's own state, when the row that names it knows. */
  health?: Lamp | undefined;
}) {
  if (value === null || value === undefined || value.length === 0) {
    return <span className="absent">{EMPTY_CELL}</span>;
  }
  const ref = parseRef(value);
  if (ref === null) {
    return <span className="mono">{value}</span>;
  }
  return (
    <ObjectRef
      kind={ref.kind}
      name={ref.name}
      namespace={ref.namespace}
      contextNamespace={contextNamespace}
      health={health}
    />
  );
}
