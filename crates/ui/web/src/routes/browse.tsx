import { Link, createFileRoute, redirect } from "@tanstack/react-router";
import { Camera } from "lucide-react";
import { type ReactNode, useEffect } from "react";

import { useBrowseSession, useSnapshot, useSnapshotTree } from "../api/hooks";
import { ErrorState } from "../components/ErrorState";
import { LoadingState } from "../components/LoadingState";
import { readState, visibleData } from "../components/readState";
import { StaleNotice } from "../components/StaleNotice";
import { ActiveSnapshot, BrowseNote } from "../components/browse/ActiveSnapshot";
import { Breadcrumbs } from "../components/browse/Breadcrumbs";
import { Listing, RefusedPath } from "../components/browse/Listing";
import { SessionBar } from "../components/browse/SessionBar";
import { browsed } from "../components/browse/browsed";
import {
  browseOffsetParam,
  browsePathParam,
  classifyBrowseFailure,
  parseSnapshotParam,
  validateBrowsePath,
} from "../components/browse/browse";
import { namespaceFromSearch } from "../util/namespace";

/**
 * Browse: what is actually inside a snapshot.
 *
 * This is the screen where "the backup ran" becomes "the backup contains my
 * data", so everything it shows is read live out of the repository rather
 * than out of a status field. That has a price, and the price is the point of
 * [`SessionBar`]: listing a directory needs a mover pod holding the
 * repository open, with that repository's credentials mounted, execed into as
 * the signed-in user. The panel says so where the session is started.
 *
 * **The files start high on the page.** There is no introduction above the
 * snapshot's head, and a running session is one line under it
 * ([`SessionBar`]), so the listing is what the screen is given to.
 *
 * **The snapshot is part of the address** (`?snapshot=namespace/name`), and
 * the head of the page says which one it is and picks another. A snapshot's
 * drawer opens this page with its own already chosen. The last one browsed is
 * kept for the tab, so coming back to Browse from the sidebar lands on it
 * again rather than on an empty picker; the address still wins whenever it
 * names one.
 *
 * **No session is a state, not an error** — and it arrives two ways. `GET
 * …/session` answers `404` while `…/tree` answers `409`, both carrying
 * `urn:kopiur:problem:session-required`, so both are matched on the problem's
 * **type** and never on its status (addenda item 14). The first is the
 * ordinary case, folded to `null` by `useBrowseSession`; the second is the
 * session lapsing between the page render and a click, which renders the same
 * prompt with a line saying the session ended.
 */
export interface BrowseSearch {
  /** The snapshot being browsed, as `namespace/name`. */
  snapshot?: string;
  /** The directory being listed, relative to the snapshot root. */
  path?: string;
  /** Index of the first entry shown. */
  offset?: number;
}

export const Route = createFileRoute("/browse")({
  validateSearch: (search: Record<string, unknown>): BrowseSearch => {
    const out: BrowseSearch = {};
    // A snapshot or path the page cannot use is KEPT, not dropped: dropped, a
    // shared link would silently show something nobody asked for; kept, the
    // page can name the value it refused.
    const snapshot = browsePathParam(search.snapshot);
    if (snapshot.length > 0) {
      out.snapshot = snapshot;
    }
    const path = browsePathParam(search.path);
    if (path.length > 0) {
      out.path = path;
    }
    const offset = browseOffsetParam(search.offset);
    if (offset > 0) {
      out.offset = offset;
    }
    return out;
  },
  beforeLoad: ({ search }) => {
    const raw: Record<string, unknown> = search;
    if (raw.snapshot !== undefined) {
      return;
    }
    const last = browsed.stored();
    if (last === null) {
      return;
    }
    const scope = namespaceFromSearch(raw);
    redirect({
      throw: true,
      to: "/browse",
      search: { ...(scope !== undefined ? { namespace: scope } : {}), snapshot: last },
      replace: true,
    });
  },
  component: BrowseRoute,
});

function BrowseRoute() {
  // Re-read raw: the router hands the component the parsed value even for a
  // key `validateSearch` dropped, so the declared types above are a claim
  // about the validator's output and not about what render is given.
  const search: Record<string, unknown> = Route.useSearch();
  const scope = namespaceFromSearch(search);
  const asked = browsePathParam(search.snapshot);
  const target = parseSnapshotParam(asked);
  const key = target === null ? null : `${target.namespace}/${target.name}`;

  useEffect(() => {
    if (key !== null) {
      browsed.browse(key);
    }
  }, [key]);

  return (
    <div className="page">
      {target === null ? (
        <ActiveSnapshot target={null} value="" scope={scope}>
          {asked.length > 0 ? (
            <BrowseNote title="That is not a snapshot address">
              The address asked for <span className="mono">{asked}</span>. A snapshot is named as{" "}
              <span className="mono">namespace/name</span>. Pick one above.
            </BrowseNote>
          ) : (
            <BrowseNote
              title="Pick a snapshot to browse"
              action={
                <Link
                  className="button"
                  to="/snapshots"
                  search={scope !== undefined ? { namespace: scope } : {}}
                >
                  <Camera size={14} strokeWidth={2} aria-hidden="true" />
                  Snapshots
                </Link>
              }
            >
              Choose one above, or open a snapshot from the list and use its Browse files button.
            </BrowseNote>
          )}
        </ActiveSnapshot>
      ) : (
        <Browser
          // A new snapshot is a new browser: nothing of the last one's
          // listing state may carry over.
          key={key}
          namespace={target.namespace}
          name={target.name}
          scope={scope}
          search={search}
        />
      )}
    </div>
  );
}

interface BrowserProps {
  namespace: string;
  name: string;
  scope: string | undefined;
  search: Record<string, unknown>;
}

/** One snapshot's session and listing — or why it cannot be browsed. */
function Browser({ namespace, name, scope, search }: BrowserProps) {
  const asked = browsePathParam(search.path);
  const path = validateBrowsePath(asked);
  const offset = browseOffsetParam(search.offset);

  // The operator says up front whether there are files to read. Asked first,
  // so a failed or still-running backup never costs a session request.
  const detail = useSnapshot(namespace, name);
  // What it last said stands through a refresh that fails: a snapshot that
  // cannot be browsed does not become browsable because a poll was dropped.
  const known = visibleData(detail);
  const blocked = known !== undefined && !known.browsable;
  const blocker = blocked ? known.browseBlocker : null;
  const session = useBrowseSession(namespace, name, {
    enabled: known !== undefined ? known.browsable : detail.isError,
  });
  const treeParams = { path: path ?? "", offset };
  const tree = useSnapshotTree(namespace, name, treeParams, {
    // Never issue a read that cannot be served: without a session `…/tree` is
    // a guaranteed 409, and a path the server refuses is a guaranteed 400.
    enabled: visibleData(session) != null && path !== null,
  });

  // A refresh that fails over an answer already on screen keeps the answer
  // (`readState.ts`): a 503 on a poll must not take a listing away.
  const sessionRead = readState(session);
  const treeRead = readState(tree);

  // The session can lapse between the page render and this listing, and the
  // read is the first thing that finds out. Its 409 supersedes the session
  // query's cached answer: the prompt is the truth, not the running panel.
  const treeFailure = tree.error !== null ? classifyBrowseFailure(tree.error.problem) : null;
  const lapsed = treeFailure?.state === "sessionRequired";
  const live = lapsed || sessionRead.state !== "ready" ? null : sessionRead.data;

  const card = (body: ReactNode) => (
    <ActiveSnapshot target={{ namespace, name }} value={`${namespace}/${name}`} scope={scope}>
      {body}
    </ActiveSnapshot>
  );

  if (blocked) {
    return card(
      <BrowseNote title={`${name} cannot be browsed`}>
        {blocker ?? "The operator did not say why."}
      </BrowseNote>,
    );
  }

  if (sessionRead.state === "loading") {
    return card(<LoadingState what={`the browse session for ${name}`} rows={3} />);
  }

  // A failure the hook did not fold to `null` — a 403 on the session read, a
  // gateway's 502. The prompt would be a lie here: nothing was asked and
  // refused, the question itself could not be put.
  if (sessionRead.state === "failed") {
    return card(
      <ErrorState
        problem={sessionRead.problem}
        what={`the browse session for ${name}`}
        onRetry={
          classifyBrowseFailure(sessionRead.problem).state === "tooLarge"
            ? undefined
            : () => void session.refetch()
        }
      />,
    );
  }

  return (
    <>
      {card(
        <>
          {sessionRead.stale !== null ? (
            <StaleNotice stale={sessionRead.stale} onRetry={() => void session.refetch()} />
          ) : null}
          <SessionBar namespace={namespace} name={name} session={live} lapsed={lapsed} />
        </>,
      )}
      {live === null ? null : (
        <section className="page__section" aria-label="Snapshot contents">
          {path === null ? (
            <RefusedPath asked={asked} namespace={namespace} name={name} scope={scope} />
          ) : (
            <>
              <Breadcrumbs
                namespace={namespace}
                name={name}
                path={path}
                rootLabel={name}
                scope={scope}
              />
              {treeRead.state === "ready" && treeRead.stale !== null ? (
                <StaleNotice stale={treeRead.stale} onRetry={() => void tree.refetch()} />
              ) : null}
              <Listing
                namespace={namespace}
                name={name}
                path={path}
                scope={scope}
                pending={tree.isPending || tree.isFetching}
                problem={treeRead.state === "failed" ? treeRead.problem : undefined}
                listing={treeRead.state === "ready" ? treeRead.data : undefined}
                onRetry={() => void tree.refetch()}
              />
            </>
          )}
        </section>
      )}
    </>
  );
}
