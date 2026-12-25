import { screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { problemBanner } from "../../../api/problem";
import { jsonResponse, mockApi, mountApp } from "../../../test-utils";
import { detail, drawer, NAS } from "./RepositoryDrawer.test-utils";

beforeEach(() => {
  problemBanner.dismiss();
});

describe("Repository drawer — where it sits", () => {
  const copy = (namespace: string, phase: "succeeded" | "failed") => ({
    namespace,
    name: "offsite",
    source: `Repository/${namespace}/nas`,
    destination: "ClusterRepository/shared",
    cron: "0 3 * * *",
    suspended: false,
    phase,
    lastReplicated: null,
    identitiesSelected: 1,
    snapshotsCopied: 1,
    alreadyPresent: 0,
    failed: 0,
    pruned: 0,
  });

  it("chains what fires it and what writes it, to it, to what copies it", async () => {
    mockApi({
      "/api/v1/repositories/repository/nas": jsonResponse({
        ...detail,
        schedules: [
          {
            namespace: "media",
            name: "nightly-cron",
            policy: "nightly",
            cron: "0 2 * * *",
            suspended: false,
            consecutiveFailures: 0,
            readinessMode: "reconciled",
            gates: [],
          },
        ],
      }),
      "/api/v1/policies": jsonResponse([]),
      "/api/v1/replications": jsonResponse({ repository: [], snapshot: [] }),
    });
    mountApp(NAS);
    const chain = await within(await drawer()).findByRole("list", { name: "Where this sits" });
    const steps = within(chain).getAllByRole("listitem", { name: /./ });
    expect(steps.map((s) => s.getAttribute("aria-label"))).toEqual([
      "Fired by",
      "Written by",
      "Copies to",
    ]);
    // No row for "nightly" came back: it is still named, as a reference.
    expect(
      within(chain)
        .getByRole("link", { name: /SnapshotPolicy.*nightly/ })
        .getAttribute("href"),
    ).toMatch(/inspect=[^&]+%2Csnapshot-policy%2Fmedia%2Fnightly$/);
  });

  it("joins a replication on kind, namespace and name — never a same-named one elsewhere", async () => {
    mockApi({
      "/api/v1/repositories/repository/nas": jsonResponse(detail),
      "/api/v1/policies": jsonResponse([]),
      "/api/v1/replications": jsonResponse({
        repository: [],
        snapshot: [copy("prod", "succeeded"), copy("media", "failed")],
      }),
    });
    mountApp(NAS);
    const chain = await within(await drawer()).findByRole("list", { name: "Where this sits" });
    const copies = within(chain).getByRole("listitem", { name: "Copies to" });
    await waitFor(() => {
      expect(copies.querySelector(".health")).toHaveAttribute("data-health", "failed");
    });
  });

  it("keeps a replication it cannot read as text, and the drawer standing", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => undefined);
    mockApi({
      "/api/v1/repositories/repository/nas": jsonResponse({
        ...detail,
        // An older server's bare name, and a kind this bundle does not know.
        replicationsOut: ["offsite", { kind: "bucketReplication", namespace: "media", name: "b" }],
      }),
    });
    mountApp(NAS);
    const chain = await within(await drawer()).findByRole("list", { name: "Where this sits" });
    const copies = within(chain).getByRole("listitem", { name: "Copies to" });
    expect(copies).toHaveTextContent("offsite");
    expect(copies).toHaveTextContent("bucketReplication");
    expect(screen.getByRole("status", { name: "Repository verdict" })).toBeInTheDocument();
  });

  it("names an unloaded replication in the kind the server gave, not a guessed one", async () => {
    mockApi({
      "/api/v1/repositories/repository/nas": jsonResponse({
        ...detail,
        replicationsOut: [{ kind: "repositoryReplication", namespace: "media", name: "blobsync" }],
      }),
      "/api/v1/policies": jsonResponse([]),
      "/api/v1/replications": jsonResponse({ repository: [], snapshot: [] }),
    });
    mountApp(NAS);
    const chain = await within(await drawer()).findByRole("list", { name: "Where this sits" });
    const copies = within(chain).getByRole("listitem", { name: "Copies to" });
    expect(copies.querySelector('.ref[data-kind="repository-replication"]')).toHaveTextContent(
      "blobsync",
    );
  });
});
