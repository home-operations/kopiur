---
title: RBAC reference
---

Everything Kopiur is allowed to do in your cluster, in one place. Use it for security review, for scoping a namespaced install, and for debugging `Forbidden` errors.

Kopiur runs as **five principals**:

| ServiceAccount                      | Who uses it                                                                                                                                             | Bound to                                                                   |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------- |
| `kopiur-controller`                 | The controller Deployment **and** the admission webhook Deployment (they share one ServiceAccount)                                                      | `kopiur-controller` ClusterRole (cluster scope) or Role (namespaced scope) |
| `kopiur-mover`                      | Every ordinary mover `Job` (snapshot, restore, bootstrap, maintenance, verify, replicate, pin, delete)                                                  | `kopiur-mover` ClusterRole/Role                                            |
| `kopiur-snapshot-replication-mover` | Only `SnapshotReplication` mover Jobs                                                                                                                   | `kopiur-snapshot-replication-mover` ClusterRole/Role                       |
| `kopiur-stream-mover`               | Only mover Jobs for a [`stream` source](/stream-sources/) or a `streamExec` restore target. **The only mover principal that holds `pods/exec`**         | `kopiur-stream-mover` ClusterRole/Role                                     |
| `kopiur-central-mover`              | Only the mover Jobs that a `ClusterRepository` with [`execution.mode: Central`](/central-execution/) runs in the operator namespace. Cluster scope only | `kopiur-central-mover` ClusterRole                                         |

The authoritative definitions are **generated** by `cargo xtask gen-rbac` into `deploy/rbac/`, as `operator-clusterrole.yaml`, `operator-role.yaml`, `mover-clusterrole.yaml` and `mover-role.yaml`.

The Helm chart templates, under `deploy/helm/kopiur/templates/`, are hand-synced copies of those files. If this page and the chart ever disagree, `deploy/rbac/` wins. Regenerate with `mise run gen`, and check for drift with `mise run gen-check`.

## The controller / webhook (`kopiur-controller`)

What each rule is **for**, grouped by purpose:

| API group → resources                                                                                                                                                                                                  | Verbs                                             | Why                                                                                                                                                                                                                                                                                                                                   |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `kopiur.home-operations.com` → all 9 CRDs (`repositories`, `snapshotpolicies`, `snapshots`, `snapshotschedules`, `restores`, `maintenances`, `repositoryreplications`, `snapshotreplications`, `clusterrepositories`†) | get, list, watch, create, update, patch, delete   | Reconcile every kind; schedules **create** `Snapshot` CRs; repositories **create** owned `Maintenance` CRs; retention **deletes** pruned `Snapshot` CRs.                                                                                                                                                                              |
| same group → each CRD's `/status` and `/finalizers`                                                                                                                                                                    | get, update, patch                                | Status is written via server-side apply (**a PATCH, so `patch` is required, not just `update`**); finalizers gate snapshot deletion.                                                                                                                                                                                                  |
| core → `pods`, `persistentvolumeclaims`, `configmaps`                                                                                                                                                                  | get, list, watch, create, update, patch, delete   | Resolve workload pods for `inheritSecurityContextFrom` and hooks; create restore-target / cache PVCs; write the bootstrap result ConfigMap and sweep legacy work-spec ConfigMaps.                                                                                                                                                     |
| core → `pods/exec`                                                                                                                                                                                                     | create, get                                       | Run `hooks.beforeSnapshot/afterSnapshot` `workloadExec` commands inside the workload pod (quiesce/resume).                                                                                                                                                                                                                            |
| core → `events` **and** `events.k8s.io` → `events`                                                                                                                                                                     | create, patch                                     | The kube `Recorder` writes `events.k8s.io/v1` Events; **both** groups are needed (a common gotcha: without `events.k8s.io` every event write 403s).                                                                                                                                                                                   |
| core → `secrets`                                                                                                                                                                                                       | get, list, watch, create, patch, delete           | Read repository credential Secrets (and re-reconcile when they change); **create/patch/delete** is the credential-projection feature (copying a repo's Secret into a consumer namespace, plus reaping the copies: legacy-copy sweep, reap-on-shrink, reap-on-disable) and the self-managed webhook TLS Secret.                        |
| `batch` → `jobs`                                                                                                                                                                                                       | get, list, watch, create, update, patch, delete   | Create and track the mover Jobs; reap them per `failedJobsHistoryLimit`.                                                                                                                                                                                                                                                              |
| `snapshot.storage.k8s.io` → `volumesnapshots`; `groupsnapshot.storage.k8s.io` → `volumegroupsnapshots`                                                                                                                 | get, list, watch, create, **patch**, delete       | CSI snapshot / group-snapshot copy methods (`SnapshotPolicy.spec.copyMethod`).                                                                                                                                                                                                                                                        |
| `gateway.networking.k8s.io` → `referencegrants`                                                                                                                                                                        | create, patch, delete                             | [Central execution](/central-execution/) only: the per-`Snapshot` `ReferenceGrant` that lets the staged PVC in the operator namespace restore from one `VolumeSnapshot` in the workload namespace. The rule is inert when the Gateway API CRD is not installed.                                                                       |
| core → `serviceaccounts`; `rbac.authorization.k8s.io` → `rolebindings`                                                                                                                                                 | get, **list, watch** (SAs), create, update, patch | Mint the per-namespace mover ServiceAccount + RoleBinding on demand (see below). `list`/`watch` on ServiceAccounts re-reconciles a repository the moment its `auth.workloadIdentity` SA is created.                                                                                                                                   |
| core → `namespaces`                                                                                                                                                                                                    | get, list, watch                                  | Read the two per-namespace opt-in annotations — `kopiur.home-operations.com/privileged-movers` (elevated mover) and `kopiur.home-operations.com/stream-exec-movers` (the `pods/exec` grant, the one check that fails **closed** when this read is unavailable) — and drive `pvcSelector` namespace selection. _(Cluster scope only.)_ |
| `groupsnapshot.storage.k8s.io` → `volumegroupsnapshotclasses`                                                                                                                                                          | get, list, watch                                  | Resolve the group-snapshot class for `groupBy: VolumeGroupSnapshot`, the same way `volumesnapshotclasses` is resolved for per-volume staging. _(Cluster scope only, which is why group staging needs `installScope: cluster`.)_                                                                                                       |
| `admissionregistration.k8s.io` → `validatingwebhookconfigurations`, `mutatingwebhookconfigurations` (names `kopiur-validating` / `kopiur-mutating` only)                                                               | get, patch                                        | Inject the self-managed CA bundle into the webhook configurations (`webhook.tls.mode: self`). _(Cluster scope only.)_                                                                                                                                                                                                                 |
| core → `secrets` (name `kopiur-webhook-tls` only)                                                                                                                                                                      | update, patch                                     | Rotate the self-managed webhook serving certificate.                                                                                                                                                                                                                                                                                  |

† In a **namespaced install**, meaning `installScope: namespaced`, the Role drops three things: `clusterrepositories`, because it is a cluster-scoped kind, the webhook-configuration rule, and the `namespaces` rule. Dropping `namespaces` is also why the privileged-mover gate fails _open_ there: the operator cannot read namespace annotations, and the install is already confined to admin-chosen namespaces.

The [stream-exec gate](/stream-sources/#if-kopiur-is-installed-namespace-scoped) is the one exception that fails **closed** instead, because `pods/exec` in a namespace is a much larger grant than an elevated container — arbitrary code execution in every pod there, on a ServiceAccount that outlives the Job. A namespaced install therefore refuses `stream` sources until you add the one read back with `rbacNamespaceReadForStreamSources: true`, which emits a supplementary ClusterRole granting `get` on `namespaces` and nothing else. `pvc` and `nfs` sources need none of this.

## The mover (`kopiur-mover`)

The mover is deliberately tiny. It can only report its result and read back what a prior attempt reported:

| API group → resources                                | Verbs      | Why                                                                                                                                                                                                                                                                                                                                   |
| ---------------------------------------------------- | ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `kopiur.home-operations.com` → every CRD's `/status` | get, patch | `patch`: progress and the terminal result (snapshot id, stats, timing, `logTail`, `failure`) onto the CR that owns the Job. `get`: a restore mover re-reads the CR's pinned `status.resolved` through the status subresource, so a retried Job pod restores the same snapshot a prior attempt chose instead of re-resolving "latest". |
| core → `configmaps`                                  | get, patch | Write bootstrap results back to the result ConfigMap (the work spec itself rides the Job env).                                                                                                                                                                                                                                        |

It cannot read Secrets, because credentials arrive through `envFrom` on the Job. It cannot create or delete anything, and it cannot touch other namespaces.

### The snapshot-replication mover (`kopiur-snapshot-replication-mover`)

A [`SnapshotReplication`](/snapshot-replication/) run materializes each copied snapshot as a `Snapshot` object, and reaps discovered duplicates. Its mover therefore needs verbs no other mover may have.

That is exactly why it is a **separate** principal rather than a widening of `kopiur-mover`: a compromised backup mover pod must not be able to delete every `Snapshot` object in the namespace.

| API group → resources                                          | Verbs                            | Why                                                                                                                                                                                                       |
| -------------------------------------------------------------- | -------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `kopiur.home-operations.com` → `snapshots`                     | get, list, create, patch, delete | Create the copy `Snapshot` CRs (`origin: replicated`), stamp the `pruned-by` annotation before a `retention`-mode prune, delete pruned copies, copies whose snapshot is gone, and race-window duplicates. |
| same group → `snapshots/status`, `snapshotreplications/status` | get, patch                       | Write each copy's status atomically; report the run's terminal result and `lastRun` counters.                                                                                                             |
| core → `configmaps`                                            | get, patch                       | Same result-reporting channel as the ordinary mover.                                                                                                                                                      |

Like `kopiur-mover`, its ServiceAccount and RoleBinding are minted per namespace on demand, and it cannot read Secrets.

### The stream-source mover (`kopiur-stream-mover`)

A [`stream` source](/stream-sources/) backs up the **stdout of a command run inside a workload pod**, and a `streamExec` restore target pipes bytes back into one. Doing that needs `pods/exec` in the workload's namespace. This is the largest grant Kopiur mints, and the most important one to review:

| API group → resources                                | Verbs           | Why                                                                            |
| ---------------------------------------------------- | --------------- | ------------------------------------------------------------------------------ |
| `kopiur.home-operations.com` → every CRD's `/status` | get, patch      | Same result-reporting channel as the ordinary mover.                           |
| core → `configmaps`                                  | get, patch      | Same result-reporting channel as the ordinary mover.                           |
| core → `pods`                                        | get, list       | Resolve `stream.workloadExec.podSelector` to one Running pod in the namespace. |
| core → `pods/exec`                                   | **create**, get | Run the dump or restore command inside that pod.                               |

`create` on `pods/exec` in a namespace is **arbitrary code execution in every pod in that namespace**, as whatever UID those containers run as. Three things bound it:

1. **It is a separate principal.** `pods/exec` never reaches `kopiur-mover`, the ServiceAccount every ordinary backup Job in the namespace runs as. That separation is the whole design, and it survives long release names because all the mover names are built from one pre-capped stem (`kopiur.moverBaseName` in the chart) rather than truncated after the suffix is appended.
2. **It is bound per namespace**, through a namespaced RoleBinding the controller mints in the workload namespace — never a ClusterRoleBinding. `resourceNames` genuinely cannot narrow it further: the pod name is not known until the selector resolves at run time, and RBAC has no label-selector form.
3. **A cluster admin must opt the namespace in**, with `kubectl annotate namespace <ns> kopiur.home-operations.com/stream-exec-movers=true`. Without it, `Snapshot`s and `Restore`s for stream work sit in `Pending` with `MoverPermitted=False` / `StreamExecNotPermitted`. This check [fails **closed**](/stream-sources/#if-kopiur-is-installed-namespace-scoped), including when the Namespace cannot be read.

:::caution[Withdrawing the annotation does not revoke the grant]

The ServiceAccount and RoleBinding are minted on demand and carry **no owner reference**, so nothing deletes them: removing the annotation (or the last stream policy) stops new stream Jobs, but the `<release>-stream-mover` ServiceAccount and its RoleBinding stay in that namespace, and anyone who can create a Pod there can set `serviceAccountName` to it. Revoking is an explicit, two-command step:

```sh
kubectl delete rolebinding  kopiur-stream-mover -n <ns>
kubectl delete serviceaccount kopiur-stream-mover -n <ns>
```

Substitute your release's prefix if `fullnameOverride`/the release name is not `kopiur`, and delete the RoleBinding **first** — it is the object that carries the privilege. See [Streamed command sources → Revoking the opt-in](/stream-sources/#revoking-the-opt-in).
:::

### The central mover (`kopiur-central-mover`)

A backup, a restore that hands its volume over, a verification, and a snapshot pin under [`execution.mode: Central`](/central-execution/) each run their mover Job in the operator namespace. The mover still reports to the `Snapshot`, `Restore` or `SnapshotPolicy` object, which lives in the workload namespace. Its identity therefore spans two namespaces:

- the `kopiur-central-mover` ServiceAccount lives in the operator namespace, and
- a `kopiur-central-mover` RoleBinding in each namespace that uses central execution names that ServiceAccount.

One ServiceAccount is bound in many namespaces, so its role is the smallest of all the movers:

| API group → resources                                                                           | Verbs      | Why                                                                                                                                                              |
| ----------------------------------------------------------------------------------------------- | ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `kopiur.home-operations.com` → `snapshots/status`, `restores/status`, `snapshotpolicies/status` | get, patch | Report progress and the result onto the object the mover works for: the `Snapshot` (a backup or a pin), the `Restore`, or the `SnapshotPolicy` (a verification). |

It holds no `configmaps` verbs and no other status kind. The generic mover role holds both, and a ServiceAccount that carried them in every tenant namespace at once would be a cluster-wide write.

Like the other mover identities, the RoleBinding carries no owner reference and nothing deletes it. To revoke it, run `kubectl delete rolebinding kopiur-central-mover -n <ns>`.

### The runtime-minted per-namespace mover identity

Mover Jobs run in the **workload's** namespace, so before creating a Job there the controller mints two objects, idempotently, with server-side apply:

1. a `kopiur-mover` ServiceAccount in that namespace, and
2. a RoleBinding from it to the `kopiur-mover` ClusterRole, or Role.

That is what the `serviceaccounts` and `rolebindings` rules above are for.

A tenant in that namespace could create pods that _use_ the mover ServiceAccount. That is exactly why an **elevated** mover, meaning root UID, `privilegedMode`, or added capabilities, additionally requires the namespace to opt in with the `kopiur.home-operations.com/privileged-movers: "true"` annotation. See [Movers, RBAC & credentials](/movers/).

With **workload identity**, meaning `auth.workloadIdentity` on a cloud backend, the Job runs as the _user's_ federated ServiceAccount instead. The controller never creates or modifies that ServiceAccount. It only `get`s it as a preflight check, and applies a RoleBinding called `kopiur-mover-wi-<sa>` to the same `kopiur-mover` role, so the mover can still patch its own `.status`.

:::note[Auditing tip]
`kubectl auth can-i --list --as=system:serviceaccount:kopiur-system:kopiur-controller` shows the effective permissions on a live cluster. Diff it against `deploy/rbac/operator-clusterrole.yaml` if something looks off.
:::

## Browsing snapshots (`rbac.browseRole`)

The `kubectl kopiur ls`, `cat`, `download` and `browse` commands read data as the **human's** kubeconfig identity, not as a ServiceAccount.

The chart can render an opt-in ClusterRole carrying exactly what browsing needs. Set `rbac.browseRole: true` to get `<release>-browse`, and bind it yourself. A namespaced RoleBinding limits a user to browsing snapshots in that one namespace.

| API group → resources                                      | Verbs                     | Why                                                                                                                                                                                                                                                                                                              |
| ---------------------------------------------------------- | ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `kopiur.home-operations.com` → `snapshots`, `repositories` | get, list                 | Resolve the Snapshot → repository chain.                                                                                                                                                                                                                                                                         |
| `kopiur.home-operations.com` → `clusterrepositories`       | get                       | Same chain for cluster-scoped repositories.                                                                                                                                                                                                                                                                      |
| `apps` → `deployments`                                     | get, list                 | Resolve the mover image from the controller Deployment (sessions run exactly what the operator runs).                                                                                                                                                                                                            |
| `batch` → `jobs`                                           | create, get, list, delete | Find-or-create the read-only session Job; `session end`.                                                                                                                                                                                                                                                         |
| core → `configmaps`                                        | delete                    | `session end` cleans up a legacy session's work-spec ConfigMap (the spec rides the Job env today).                                                                                                                                                                                                               |
| core → `pods`                                              | get, list, watch          | Wait for the session pod to become Ready.                                                                                                                                                                                                                                                                        |
| core → `pods/log`                                          | get                       | Surface the pod's logs when the session fails to start.                                                                                                                                                                                                                                                          |
| core → `pods/exec`                                         | **create, get**           | The read path: exec the closed kopia read-command set. Both verbs: an exec over WebSocket is an HTTP **upgrade**, which is a `GET`, so the apiserver authorizes it as `get pods/exec`; `create` alone covers only the older SPDY `POST` and leaves the user refused with a bare "cannot get resource pods/exec". |

There is deliberately **no `secrets` access**. The session pod loads the repository credentials itself, so a browsing user never reads them.

Be honest about the binding's blast radius, though: `pods/exec` and `jobs delete` are namespace-wide once bound. RBAC cannot scope exec to session pods only, so bind this role only where that is acceptable.

The `--local` flag is the exception. It copies the credentials to the user's machine and therefore also needs `get` on `secrets`. Grant that separately and deliberately.

A session for a `ClusterRepository` with [`execution.mode: Central`](/central-execution/) runs in the **operator namespace**, where that repository keeps its credentials. To browse its snapshots, bind this role for the user in the operator namespace as well as in the namespace of the `Snapshot`. Grant that only to administrators: a user who can create Jobs in the operator namespace can reach every Secret in it.

## The web console (`ui.enabled`)

The optional [web console](/ui/) adds a **fourth principal** and **four human roles**. It is off by default; everything below renders only while `ui.enabled` is true.

Role names carry the release name, like everything else the chart renders: at release `kopiur` they are `kopiur-ui-viewer` and so on, and at release `backups` they are `backups-ui-viewer`. The names below use the default.

### The console's own ServiceAccount (`kopiur-ui`)

Deliberately **not** the operator's. The operator reads Secrets on every reconcile; the console must never be able to.

| API group → resources                           | Verbs            | Why                                                                                                                                                                                                                                                                                                                                                                                                            |
| ----------------------------------------------- | ---------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| core → `users`, `groups`                        | impersonate      | The whole design. Every apiserver call the console makes on your behalf is made **as you**, so Kubernetes RBAC — not the console — decides the answer. In anonymous-only mode both rules are pinned by `resourceNames` to that one identity; with `ui.auth.allowedGroups` set, the groups rule is pinned to that list, so the apiserver enforces the allow-list even if the console's own parsing were fooled. |
| `authentication.k8s.io` → `userextras/<key>`    | impersonate      | One rule **per** configured `ui.auth.impersonateExtraKeys` entry. Never `userextras/*` — RBAC has no wildcard there, so the wildcard form renders happily and authorizes nothing, failing at the first request instead of at install.                                                                                                                                                                          |
| `kopiur.home-operations.com` → all 9 CRDs       | get, list, watch | **Only when `ui.cache.enabled`** (the default): the watch-fed reflector stores behind the console's reads. Their contents are then filtered per caller with SubjectAccessReviews, so an object from a namespace you cannot list is never serialized to you. Setting `ui.cache.enabled: false` removes these rules entirely and makes every read an impersonated `LIST`.                                        |
| `authorization.k8s.io` → `subjectaccessreviews` | create           | The per-identity filter above, and the capability flags `/api/v1/me` reports. Also only with the cache on.                                                                                                                                                                                                                                                                                                     |

There is **no `secrets` rule and no `pods/exec` rule**, in any mode. The console never reads credentials, and the browse exec is performed as the _browsing user_ under `kopiur-ui-browse`, never as the console.

### The four human roles

You bind these — list your groups in `ui.rbac.bindings`, or write the ClusterRoleBinding yourself. The chart binds nobody on its own, because who may operate your backups is not a chart decision. Until you bind someone, every console screen reports `Forbidden` — which is correct, not a broken install.

| Role               | Rules                                                                                                                                                                                                                    | Bind it as                     |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------ |
| `kopiur-ui-viewer` | `get`/`list`/`watch` on the 9 CRDs; `get`/`list` on `customresourcedefinitions`; `list` on `events.k8s.io` events.                                                                                                       | ClusterRoleBinding             |
| `kopiur-ui-editor` | `create`/`delete` `snapshots`; `create` `restores`; `patch` on the 7 patched kinds (policies, schedules, repositories, clusterrepositories, maintenances, and both replication kinds); `list` `persistentvolumeclaims`.  | ClusterRoleBinding             |
| `kopiur-ui-user`   | Both of the above, by **aggregation**. The one to bind for an operator.                                                                                                                                                  | ClusterRoleBinding             |
| `kopiur-ui-browse` | `get`/`list` `snapshots`+`repositories`, `get` `clusterrepositories`; `create`/`get`/`list`/`delete` `jobs`; `get`/`delete` `configmaps`; `get`/`list`/`watch` `pods`; `get` `pods/log`; **`create`+`get` `pods/exec`**. | **RoleBinding, one namespace** |

Bind the first three cluster-wide: the console is a fleet view, and a viewer scoped to one namespace would report a healthy cluster while another namespace burned.

`kopiur-ui-browse` carries no `apps/deployments` read, unlike the CLI's `<release>-browse` role. The console is told its mover image through `KOPIUR_MOVER_IMAGE` instead, so a browsing user never needs to read the controller Deployment.

The chart also renders a namespaced `kopiur-ui-doctor` Role in the operator's own namespace, so doctor's "controller running" check can list the operator Deployment there. Without it that one check is reported as not permitted and nothing else changes.

None of these roles can read Secrets, and none can create a `SnapshotPolicy`. So for a console user, doctor reports `webhook-admits` as **Not permitted**, and `credentials-present` as **Not permitted** or as a pass with a note. See [Doctor in the console](/ui/#doctor-in-the-console). Do not add `secrets` to these roles to change that.

### Granting `kopiur-ui-browse` grants that namespace's repository credentials

A browse session runs a mover pod that **loads the repository credentials from its own environment**, and RBAC cannot narrow `pods/exec create` to one pod. So anyone bound to `kopiur-ui-browse` in a namespace can exec into that session pod and print those credentials with `env`.

Bind it per namespace, with a `RoleBinding`, to people you would hand those credentials to anyway — never with a `ClusterRoleBinding`, which is every namespace's credentials at once. That is why the role is shipped separately instead of aggregating into `kopiur-ui-user`.

:::note[Why `pods/exec` carries two verbs]

Kubernetes authorizes a subresource request by its HTTP method. An exec over
WebSocket is an HTTP **upgrade**, which is a `GET`, so the apiserver asks the
authorizer for `get pods/exec`. The older SPDY exec is a `POST`, which maps to
`create`. Both roles therefore grant **both** verbs; with only `create`, every
browse is refused with `cannot get resource "pods/exec"`, which reads like a
missing binding rather than a missing verb.

:::

`ui.rbac.execPolicy.enabled` renders a `ValidatingAdmissionPolicy` narrowing those subjects' `pods/exec` to `kopiur-browse-*` pods running `/usr/local/bin/kopia`. It stops `env` and a shell; it does not un-grant anything above. See [the web console page](/ui/#the-one-mitigation-rbac-cannot-express) for its current caveats.
