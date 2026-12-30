import { useRouter, useRouterState } from "@tanstack/react-router";

import { nameQuery } from "./nameFilter";

/**
 * The page's `?q=` and how to change it.
 *
 * The filter is the URL's, like every other filter and the sort, so a
 * filtered list is a link. A change replaces the history entry rather than
 * adding one — Back should leave the list, not undo a word a letter at a time
 * — and drops `offset`: a window over the old filter means nothing under a
 * new one.
 */
export function useNameQuery(): [string | undefined, (next: string) => void] {
  const router = useRouter();
  const { search, go } = useSearchWithout();
  const query = nameQuery(search.q);
  const set = (next: string) => {
    const wanted = nameQuery(next);
    // Against the URL as it is now, like the change itself (`go`).
    if (wanted === nameQuery((router.state.location.search as Record<string, unknown>).q)) return;
    go(["q"], wanted === undefined ? {} : { q: wanted });
  };
  return [query, set];
}

/**
 * Clears a list's filters: drops the named search keys (and the page window)
 * and keeps everything else — the namespace is the shell's, and the order and
 * an open drawer are the reader's own.
 */
export function useClearFilters(keys: readonly string[]): () => void {
  const { go } = useSearchWithout();
  return () => {
    go(keys, {});
  };
}

function useSearchWithout() {
  const router = useRouter();
  const location = useRouterState({ select: (s) => s.location });
  const search = location.search as Record<string, unknown>;
  const go = (drop: readonly string[], set: Record<string, string>) => {
    // Read when it is called, not when it was rendered: a debounced change
    // fires after the page may have moved (another namespace, an opened
    // drawer), and a search built from the render it was typed in would put
    // the old page back.
    const now = router.state.location;
    const rest = Object.fromEntries(
      Object.entries(now.search as Record<string, unknown>).filter(
        ([key]) => !drop.includes(key) && key !== "offset",
      ),
    );
    void router.navigate({
      to: now.pathname,
      search: { ...rest, ...set } as never,
      replace: true,
      resetScroll: false,
    });
  };
  return { search, go };
}
