import { describe, expect, it } from "vitest";

import type { RepositorySummary } from "../api/types";
import { EMPTY_CELL } from "../util/format";
import {
  accessLabel,
  catalogCoverageNote,
  filterByHealth,
  isHealthKey,
  repositoryPhaseLabel,
  repositorySuspendKind,
  repositoryVerdict,
  storageFact,
  storageVisible,
} from "./repository";
import { suspendable, suspendReviewNamespace } from "./actions/suspendable";

function summary(over: Partial<RepositorySummary> = {}): RepositorySummary {
  return {
    kind: "Repository",
    kindPath: "repository",
    name: "nas",
    namespace: "media",
    phase: "ready",
    health: "healthy",
    backend: "S3",
    mode: "ReadWrite",
    access: "direct",
    suspended: false,
    snapshotCount: 412,
    totalSizeBytes: 987654321,
    indexBlobCount: 17,
    lastObservedAt: null,
    serverEndpoint: null,
    admits: null,
    ...over,
  };
}

describe("isHealthKey", () => {
  it("accepts every lamp the health strip links with", () => {
    for (const key of ["healthy", "degraded", "failed", "suspended", "pending", "unknown"]) {
      expect(isHealthKey(key)).toBe(true);
    }
  });

  it("rejects anything else, so a hand-edited ?health= cannot filter to nothing silently", () => {
    expect(isHealthKey("archived")).toBe(false);
    expect(isHealthKey("")).toBe(false);
    expect(isHealthKey(3)).toBe(false);
    expect(isHealthKey(undefined)).toBe(false);
  });
});

describe("repositoryPhaseLabel", () => {
  it("titles each unit variant", () => {
    expect(repositoryPhaseLabel("ready")).toBe("Ready");
    expect(repositoryPhaseLabel("initializing")).toBe("Initializing");
    expect(repositoryPhaseLabel("degraded")).toBe("Degraded");
    expect(repositoryPhaseLabel("failed")).toBe("Failed");
    expect(repositoryPhaseLabel("pending")).toBe("Pending");
  });

  it("renders a newer operator's phase as the raw word it wrote", () => {
    expect(repositoryPhaseLabel({ unknown: { raw: "Reconciling" } })).toBe("Reconciling");
  });

  it("is the empty cell when the operator has written no phase at all", () => {
    expect(repositoryPhaseLabel(null)).toBe(EMPTY_CELL);
    expect(repositoryPhaseLabel(undefined)).toBe(EMPTY_CELL);
  });
});

describe("catalogCoverageNote", () => {
  it("adds nothing when the count is the whole repository, or coverage is unreported", () => {
    expect(catalogCoverageNote("complete", "direct")).toBeNull();
    expect(catalogCoverageNote(null, "direct")).toBeNull();
    expect(catalogCoverageNote(undefined, "direct")).toBeNull();
  });

  it("says a capped or partial count is only the newest window", () => {
    expect(catalogCoverageNote("capped", "direct")).toBe("newest window only");
    expect(catalogCoverageNote("partial", "direct")).toContain("not expired");
  });

  it("says a kopia server's listing is what the login may see, not a window", () => {
    const note = catalogCoverageNote("partial", NAS_SERVER);
    expect(note).toBe(
      "at most what the server shows this login, and possibly only the newest; deleted snapshots are not expired",
    );
  });

  it("renders a newer operator's coverage as the raw word it wrote", () => {
    expect(catalogCoverageNote({ unknown: { raw: "Sampled" } }, "direct")).toBe("Sampled");
  });
});

const NAS_SERVER: RepositorySummary["access"] = {
  kopiaServer: { url: "https://kopia.example.com:51515", login: "kopiur@home" },
};

describe("accessLabel", () => {
  it("separates how clients reach the repository from what they may do", () => {
    expect(accessLabel("direct")).toBe("Direct to backend");
    expect(accessLabel("hostsWebUi")).toBe("Direct, hosts a web UI");
    expect(accessLabel(NAS_SERVER)).toBe("Through a kopia server");
  });

  it("renders a way in from a newer server as the word it sent", () => {
    expect(accessLabel({ relay: {} } as unknown as RepositorySummary["access"])).toContain("relay");
  });
});

// Mid-rollout an old pod answers a new page without the field, and a newer pod can
// send a variant this bundle does not know. Neither may pass for direct storage.
describe("an access this bundle cannot read", () => {
  const missing = undefined as unknown as RepositorySummary["access"];
  const newer = { relay: {} } as unknown as RepositorySummary["access"];
  const newerWord = "relayed" as unknown as RepositorySummary["access"];

  it("is not reported when it is missing", () => {
    expect(accessLabel(missing)).toBe("not reported");
  });

  it("never reads as direct", () => {
    for (const access of [missing, newer, newerWord]) {
      expect(repositoryVerdict(summary({ access })).text).not.toContain("directly");
      expect(storageFact(access, "941.9 MiB")).toEqual({ absent: "quiet", text: "not reported" });
      expect(storageVisible(access)).toBe(false);
      expect(catalogCoverageNote("partial", access)).not.toContain("newest window only");
    }
    expect(storageFact("direct", "941.9 MiB")).toBe("941.9 MiB");
    expect(storageFact("hostsWebUi", "941.9 MiB")).toBe("941.9 MiB");
  });
});

describe("repositorySuspendKind", () => {
  it("is the row's own kindPath, never a mapping from the display kind", () => {
    expect(repositorySuspendKind(summary())).toBe("repository");
    expect(
      repositorySuspendKind(summary({ kind: "ClusterRepository", kindPath: "cluster-repository" })),
    ).toBe("cluster-repository");
  });
});

describe("the cluster-scoped split", () => {
  const cluster = summary({
    kind: "ClusterRepository",
    kindPath: "cluster-repository",
    namespace: null,
  });

  it("decides scope from the one field that also builds the URL and the body", () => {
    expect(suspendable(repositorySuspendKind(summary())).namespaced).toBe(true);
    expect(suspendable(repositorySuspendKind(cluster)).namespaced).toBe(false);
  });

  it("judges a ClusterRepository against the cluster-scoped review, never a namespaced one", () => {
    expect(suspendable(repositorySuspendKind(summary())).capability).toBe("patchRepositories");
    expect(suspendable(repositorySuspendKind(cluster)).capability).toBe("patchClusterRepositories");
  });

  it("asks a ClusterRepository's review about no namespace, whatever is passed", () => {
    expect(suspendReviewNamespace(repositorySuspendKind(summary()), "media")).toBe("media");
    expect(suspendReviewNamespace(repositorySuspendKind(cluster), "media")).toBeUndefined();
  });

  it("does not mistake the display kind for the routing token", () => {
    // A row whose display kind reads cluster-scoped but whose kindPath does
    // not is still a Repository: kindPath alone decides.
    expect(repositorySuspendKind(summary({ kind: "ClusterRepository" }))).toBe("repository");
  });
});

describe("filterByHealth", () => {
  const rows = [
    summary({ name: "a", health: "healthy" }),
    summary({ name: "b", health: "failed" }),
    summary({ name: "c", health: "failed" }),
  ];

  it("returns every row when no health is asked for", () => {
    expect(filterByHealth(rows, undefined)).toHaveLength(3);
  });

  it("keeps only the asked-for lamp", () => {
    expect(filterByHealth(rows, "failed").map((r) => r.name)).toEqual(["b", "c"]);
  });

  it("files a health this bundle has never seen under unknown, never under healthy", () => {
    const odd = [summary({ name: "d", health: "archived" as RepositorySummary["health"] })];
    expect(filterByHealth(odd, "healthy")).toHaveLength(0);
    expect(filterByHealth(odd, "unknown")).toHaveLength(1);
  });
});

describe("repositoryVerdict", () => {
  it("leads with the lamp's word and says the mode and access path", () => {
    const verdict = repositoryVerdict(summary());
    expect(verdict.lamp.key).toBe("healthy");
    expect(verdict.text).toContain("Ready");
    expect(verdict.text).toContain("read-write");
    expect(verdict.text).toContain("directly");
  });

  it("does not call a repository that hosts a web UI reached through it", () => {
    const { text } = repositoryVerdict(summary({ access: "hostsWebUi" }));
    expect(text).toContain("reached directly by every mover");
  });

  it("says movers go through a kopia server, never that they reach the storage", () => {
    const { text } = repositoryVerdict(summary({ access: NAS_SERVER }));
    expect(text).toContain("reached through a kopia server");
    expect(text).not.toContain("directly");
  });

  it("says a suspended repository is taking no new backups", () => {
    const verdict = repositoryVerdict(summary({ suspended: true, health: "suspended" }));
    expect(verdict.lamp.key).toBe("suspended");
    expect(verdict.text).toContain("no new backups");
  });

  it("never claims a phase it was not told", () => {
    const verdict = repositoryVerdict(summary({ phase: null, health: "unknown" }));
    expect(verdict.lamp.key).toBe("unknown");
    expect(verdict.text).toContain("has written no phase");
  });

  it("names read-only mode, which is a repository that cannot be written to", () => {
    expect(repositoryVerdict(summary({ mode: "ReadOnly" })).text).toContain("read-only");
  });

  it("renders a mode string this bundle does not know as the server's own word", () => {
    expect(repositoryVerdict(summary({ mode: "Append" })).text).toContain("Append");
  });
});
