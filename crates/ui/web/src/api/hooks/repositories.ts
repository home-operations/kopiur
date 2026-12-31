/** Repositories: the list, one repository, and the actions on one. */

import { apiDelete, apiPost, withQuery } from "../client";
import type { ActionReceipt, RepositoryDetail, RepositorySummary, ScanCatalogBody } from "../types";
import { repositoriesBusy, repositoryDetailBusy } from "./busy";
import { type ReadOptions, useApiMutation, useApiQuery } from "./core";
import { type Namespace, paths, queryKeys, staleTime } from "./keys";
import { POLL } from "./polling";

export function useRepositories(namespace: Namespace, options: ReadOptions = {}) {
  return useApiQuery<RepositorySummary[]>(
    queryKeys.repositories(namespace),
    withQuery(paths.repositories, { namespace }),
    { staleTime: staleTime.list, poll: { idle: POLL.idle, busy: repositoriesBusy }, ...options },
  );
}

/**
 * `kindPath` is the summary's `kindPath` field (`repository` /
 * `cluster-repository`), never derived from `kind` (addenda item 16). A
 * namespaced repository needs `namespace`; a `ClusterRepository` must not
 * send one.
 */
export function useRepository(
  kindPath: string,
  name: string,
  namespace: Namespace,
  options: ReadOptions = {},
) {
  return useApiQuery<RepositoryDetail>(
    queryKeys.repository(kindPath, name, namespace),
    withQuery(paths.repository(kindPath, name), { namespace }),
    {
      staleTime: staleTime.detail,
      poll: { idle: POLL.idle, busy: repositoryDetailBusy },
      ...options,
    },
  );
}

/** `POST /actions/scan-catalog` → 202. A `Repository` needs `namespace`. */
export function useScanCatalog() {
  return useApiMutation<ActionReceipt, ScanCatalogBody>({
    mutationFn: (body, init) => apiPost<ActionReceipt>(paths.actions.scanCatalog, body, init),
    describe: (body) =>
      `Scan the catalog of ${
        body.namespace !== null && body.namespace !== undefined ? `${body.namespace}/` : ""
      }${body.name}`,
    invalidates: () => [["repositories"], ["snapshots"], ["status"]],
  });
}

/** `DELETE /repositories/{kind}/{name}/session` → 204, no body. */
export function useEndRepositorySession() {
  return useApiMutation<
    undefined,
    {
      kindPath: string;
      name: string;
      namespace?: string | undefined;
      sessionNamespace?: string | undefined;
    }
  >({
    mutationFn: ({ kindPath, name, namespace, sessionNamespace }, init) =>
      apiDelete(
        withQuery(paths.repositorySession(kindPath, name), { namespace, sessionNamespace }),
        init,
      ),
    describe: ({ name }) => `Stop the repository session on ${name}`,
    announce: "errors",
    invalidates: ({ kindPath, name, namespace }) => [
      queryKeys.repository(kindPath, name, namespace),
      ["snapshots"],
    ],
  });
}
