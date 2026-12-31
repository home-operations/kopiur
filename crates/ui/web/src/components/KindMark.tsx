import type { ObjectKind } from "../api/types";
import { KIND_META } from "./kind";

/**
 * The kind's glyph: one monochrome icon in the muted ink. Decorative — the
 * kind is said by `KindName` or by a table's column header — and never
 * coloured: no kind has a colour of its own, because colour means status.
 */
export function KindGlyph({ kind }: { kind: ObjectKind }) {
  const meta = KIND_META[kind];
  const Icon = meta.icon;
  return (
    <span className="kind-glyph" data-kind={meta.slug} aria-hidden="true">
      <Icon strokeWidth={1.75} />
    </span>
  );
}

/**
 * The glyph under its former name, for `SidePanel` (which another change
 * owns); new code uses {@link KindGlyph}.
 */
export const KindChip = KindGlyph;

/**
 * The CRD kind as its word, in the muted ink and as written (`SnapshotPolicy`),
 * so it can be typed into `kubectl get`. Carries `label-strip__kind` too, the
 * hook the work ledger, gate list and overview tests read.
 */
export function KindName({ kind }: { kind: ObjectKind }) {
  const meta = KIND_META[kind];
  return (
    <span className="kind-name label-strip__kind" data-kind={meta.slug}>
      {meta.label}
    </span>
  );
}
