import { useNavigate } from "@tanstack/react-router";
import { Info } from "lucide-react";
import type { ReactNode } from "react";

import { useSnapshot } from "../../api/hooks";
import { ErrorState } from "../ErrorState";
import { readState } from "../readState";
import { StaleNotice } from "../StaleNotice";
import { Facts, type Fact } from "../Facts";
import { InspectLink } from "../InspectLink";
import { SnapshotField } from "../ResourceFields";
import { formatTimestamp, humanBytes, relativeTime } from "../../util/format";
import { useNow } from "../../util/useNow";
import { browseSearch, parseSnapshotParam } from "./browse";

export interface ActiveSnapshotProps {
  target: { namespace: string; name: string } | null;
  value: string;
  scope: string | undefined;
  /** The session, or what stands in for it, under the snapshot's facts. */
  children: ReactNode;
}

/**
 * The page's one card: which snapshot this is, a way to pick another, its
 * facts, and under them the browse session that reads it — the two halves of
 * one question, "what am I looking at, and can I look yet".
 */
export function ActiveSnapshot({ target, value, scope, children }: ActiveSnapshotProps) {
  const navigate = useNavigate();
  const now = useNow();
  const detail = useSnapshot(target?.namespace ?? "", target?.name ?? "", {
    enabled: target !== null,
  });
  // The facts stay through a refresh that fails (`readState.ts`).
  const read = readState(detail);
  const row = target !== null && read.state === "ready" ? read.data.row : null;
  const facts: Fact[] = [];
  if (row !== null) {
    if (row.policy != null && row.policy.length > 0) {
      facts.push({ term: "Policy", value: <span className="mono">{row.policy}</span> });
    }
    if (row.repository != null && row.repository.length > 0) {
      facts.push({ term: "Repository", value: <span className="mono">{row.repository}</span> });
    }
    const at = row.endTime ?? row.startTime;
    if (at != null) {
      facts.push({
        term: "Taken",
        value: (
          <>
            {formatTimestamp(at)} <span className="facts__age">({relativeTime(at, now)})</span>
          </>
        ),
      });
    }
    if (row.sizeBytes != null) {
      facts.push({ term: "Size", value: humanBytes(row.sizeBytes) });
    }
  }
  return (
    <section className="browse-head" aria-label="Snapshot being browsed">
      <div className="browse-head__pick">
        <SnapshotField
          id="browse-snapshot"
          label="Snapshot"
          placeholder="Choose a snapshot"
          value={value}
          onChange={(next) => {
            const picked = parseSnapshotParam(next);
            if (picked === null) return;
            void navigate({
              to: "/browse",
              search: browseSearch(picked.namespace, picked.name, { scope }),
            });
          }}
        />
        {target !== null ? (
          <InspectLink
            target={{ kind: "snapshot", namespace: target.namespace, name: target.name }}
            className="button"
          >
            <Info size={14} strokeWidth={2} aria-hidden="true" />
            Details
          </InspectLink>
        ) : null}
      </div>
      {facts.length > 0 ? <Facts label="About this snapshot" facts={facts} /> : null}
      {target !== null && read.state === "failed" ? (
        // Browsing goes on without the facts, but never silently without them.
        <ErrorState
          problem={read.problem}
          what={`the details of ${target.name}`}
          onRetry={() => void detail.refetch()}
        />
      ) : null}
      {target !== null && read.state === "ready" && read.stale !== null ? (
        <StaleNotice stale={read.stale} onRetry={() => void detail.refetch()} />
      ) : null}
      <div className="browse-head__body">{children}</div>
    </section>
  );
}

/** A state of the card's lower half that is not a session: a title, a line, maybe a way on. */
export function BrowseNote({
  title,
  action,
  children,
}: {
  title: string;
  action?: ReactNode;
  children: ReactNode;
}) {
  return (
    <div className="browse-session">
      <h2 className="browse-session__title">{title}</h2>
      <p className="browse-session__prose">{children}</p>
      {action !== undefined ? <div className="action-bar">{action}</div> : null}
    </div>
  );
}
