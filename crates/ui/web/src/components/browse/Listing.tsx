import { Link } from "@tanstack/react-router";
import { FolderOpen, FolderX } from "lucide-react";

import type { DirListing, Problem } from "../../api/types";
import { EmptyState } from "../EmptyState";
import { ErrorState } from "../ErrorState";
import { LoadingState } from "../LoadingState";
import { Pager } from "../Pager";
import { pageWindow } from "../../util/pagination";
import { breadcrumbs, browseSearch, classifyBrowseFailure } from "./browse";
import { DirTable } from "./DirTable";

export interface ListingProps {
  namespace: string;
  name: string;
  path: string;
  scope: string | undefined;
  pending: boolean;
  problem: Problem | undefined;
  listing: DirListing | undefined;
  onRetry: () => void;
}

/** One directory: its page of entries, or the reason there is none. */
export function Listing({
  namespace,
  name,
  path,
  scope,
  pending,
  problem,
  listing,
  onRetry,
}: ListingProps) {
  if (problem !== undefined) {
    const failure = classifyBrowseFailure(problem);
    // A buffer the server will not grow cannot be talked round by retrying:
    // the same manifest is read and refused again. Going up a level can
    // actually help, so that is what is offered instead.
    const tooLarge = failure.state === "tooLarge";
    const parent = breadcrumbs(path).at(-2);
    return (
      <ErrorState
        problem={problem}
        what={path.length > 0 ? `${path} in ${name}` : `the contents of ${name}`}
        onRetry={tooLarge ? undefined : onRetry}
        actions={
          tooLarge && failure.scope === "directory" && parent !== undefined ? (
            <Link
              className="button"
              to="/browse"
              search={browseSearch(namespace, name, { scope, path: parent.path })}
            >
              <FolderOpen size={14} strokeWidth={2} aria-hidden="true" />
              Up one level
            </Link>
          ) : undefined
        }
      />
    );
  }

  if (listing === undefined) {
    return <LoadingState what={path.length > 0 ? path : "the snapshot root"} rows={6} />;
  }

  const page = pageWindow({
    offset: listing.offset,
    limit: listing.limit,
    shown: listing.entries.length,
    total: listing.total,
  });
  if (listing.entries.length === 0) {
    return (
      <EmptyState
        title={
          page.total === 0
            ? `${path.length > 0 ? path : "The snapshot root"} is empty`
            : "Nothing on this page"
        }
        icon={FolderX}
      >
        {page.total === 0
          ? "This directory was empty (or excluded) when the backup ran."
          : `This directory holds ${page.total} entries, but this page starts past the last one. Go back to the first page.`}
      </EmptyState>
    );
  }

  return (
    <>
      <DirTable namespace={namespace} name={name} listing={listing} scope={scope} />
      <Pager
        label="Directory pages"
        page={page}
        pending={pending}
        step={(offset, children) => (
          <Link
            className="button"
            to="/browse"
            search={browseSearch(namespace, name, { scope, path, offset })}
          >
            {children}
          </Link>
        )}
      />
    </>
  );
}

export interface RefusedPathProps {
  asked: string;
  namespace: string;
  name: string;
  scope: string | undefined;
}

/**
 * A `?path=` the server would refuse, refused here instead.
 *
 * `validate_rel_path` rejects an absolute path and any `..` component, so
 * sending one would earn a `400` that says the same thing less usefully — and
 * would cost a pod exec to say it. Naming the value the URL carried is the
 * part that matters: a link pasted from a shell is exactly how one gets here.
 */
export function RefusedPath({ asked, namespace, name, scope }: RefusedPathProps) {
  return (
    <EmptyState title="That path cannot be browsed" icon={FolderX}>
      <p>
        The address asked for <span className="mono">{asked}</span>. A browse path is relative to
        the snapshot root: it may not start with <span className="mono">/</span> or contain{" "}
        <span className="mono">..</span>.
      </p>
      <p>
        <Link className="button" to="/browse" search={browseSearch(namespace, name, { scope })}>
          <FolderOpen size={14} strokeWidth={2} aria-hidden="true" />
          Start at the snapshot root
        </Link>
      </p>
    </EmptyState>
  );
}
