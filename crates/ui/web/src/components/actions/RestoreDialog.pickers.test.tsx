import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { ActionReceipt, RestoreBody } from "../../api/types";
import {
  ME,
  forbiddenProblem,
  jsonResponse,
  mockApi,
  pickOption,
  problemResponse,
  renderWithClient,
  sentBody,
  typeOption,
} from "../../test-utils";
import { row } from "../drawer/snapshot/SnapshotDrawer.test-utils";
import { RestoreDialog } from "./RestoreDialog";

const RESTORE = "/api/v1/actions/restore";

const receipt: ActionReceipt = {
  kind: "Restore",
  created: [{ namespace: "media", name: "recover-db" }],
  requestedAt: null,
  note: null,
};

const SNAPSHOTS = {
  "/api/v1/snapshots": jsonResponse({
    items: [row({ name: "nightly-29" }), row({ namespace: "billing", name: "ledger-7" })],
    total: 2,
    offset: 0,
    limit: 200,
  }),
};

const POLICIES = {
  "/api/v1/policies": jsonResponse([
    { namespace: "media", name: "nightly", repositories: [] },
    { namespace: "billing", name: "ledger", repositories: [] },
  ]),
};

const REPOSITORIES = {
  "/api/v1/repositories": jsonResponse([
    { kind: "Repository", kindPath: "repository", namespace: "media", name: "nas" },
    { kind: "ClusterRepository", kindPath: "cluster-repository", namespace: null, name: "shared" },
  ]),
};

async function open() {
  const user = userEvent.setup();
  const trigger = await screen.findByRole("button", { name: "Restore" });
  await waitFor(() => {
    expect(trigger).not.toHaveAttribute("aria-disabled");
  });
  await user.click(trigger);
  return user;
}

async function finish(user: ReturnType<typeof userEvent.setup>) {
  await user.type(screen.getByLabelText("Claim name"), "data");
  await user.click(screen.getByRole("radio", { name: /Leave existing files alone/ }));
  const confirm = screen.getByRole("button", { name: "Create the restore" });
  await waitFor(() => {
    expect(confirm).not.toHaveAttribute("aria-disabled");
  });
  await user.click(confirm);
}

describe("RestoreDialog — picking instead of typing", () => {
  it("picks the snapshot from the list, with the namespace it lives in", async () => {
    mockApi({ ...SNAPSHOTS, [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    await pickOption(user, "Snapshot", "media/nightly-29");
    expect(screen.getByLabelText("Snapshot")).toHaveTextContent("nightly-29");
    await finish(user);
    const expected: RestoreBody = {
      namespace: "media",
      source: { snapshotRef: { name: "nightly-29", namespace: "media" } },
      target: { pvcRef: { name: "data" } },
      overwrite: false,
    };
    expect(sentBody(RESTORE)).toEqual(expected);
  });

  it("still takes a typed snapshot name when the list is refused", async () => {
    mockApi({
      "/api/v1/snapshots": problemResponse(
        forbiddenProblem("Listing snapshots was refused.", "/api/v1/snapshots"),
      ),
      [RESTORE]: jsonResponse(receipt),
    });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    await typeOption(user, "Snapshot", "nightly-1");
    await finish(user);
    expect((sentBody(RESTORE) as RestoreBody).source).toEqual({
      snapshotRef: { name: "nightly-1" },
    });
  });

  it("picks the policy for a latest-of-policy source", async () => {
    mockApi({ ...POLICIES, [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    await pickOption(user, "Restore from", "The latest snapshot of a policy");
    await pickOption(user, "Policy", "media/nightly");
    await finish(user);
    expect((sentBody(RESTORE) as RestoreBody).source).toEqual({
      fromPolicy: { name: "nightly", namespace: "media" },
    });
  });

  it("picks an explicit repository, kind and namespace together", async () => {
    mockApi({ ...SNAPSHOTS, ...REPOSITORIES, [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    await pickOption(user, "Snapshot", "media/nightly-29");
    await user.click(screen.getByRole("button", { name: /^Advanced/ }));
    await pickOption(user, "Repository", "ClusterRepository/shared");
    await finish(user);
    // A ClusterRepository carries no namespace: the CRD forbids one.
    expect((sentBody(RESTORE) as RestoreBody).repository).toEqual({
      kind: "ClusterRepository",
      name: "shared",
    });
  });
});

describe("RestoreDialog — essentials first", () => {
  it("keeps the rare fields under a closed Advanced section", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    const advanced = screen.getByRole("button", { name: /^Advanced/ });
    expect(advanced).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByLabelText(/Only these paths/)).toBeNull();
    expect(screen.queryByLabelText("Restore name (optional)")).toBeNull();
    expect(screen.queryByRole("radio", { name: /Copy the repository/ })).toBeNull();
    // The questions that decide what is read, where it lands and what survives stay out.
    expect(screen.getByLabelText("Snapshot")).toBeInTheDocument();
    expect(screen.getByLabelText("Claim name")).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: /Overwrite them/ })).toBeInTheDocument();
    await user.click(advanced);
    expect(advanced).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByLabelText(/Only these paths/)).toBeInTheDocument();
  });

  it("holds Advanced open while a field inside it has an error", async () => {
    mockApi({ ...POLICIES, [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    await pickOption(user, "Restore from", "The latest snapshot of a policy");
    await pickOption(user, "Policy", "media/nightly");
    const advanced = screen.getByRole("button", { name: /^Advanced/ });
    await user.click(advanced);
    await user.type(screen.getByLabelText("Steps back (optional)"), "one");
    // Closing it would hide the reason the confirm is held.
    await user.click(advanced);
    expect(advanced).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByLabelText("Steps back (optional)")).toHaveAttribute("aria-invalid", "true");
    await user.clear(screen.getByLabelText("Steps back (optional)"));
    await user.click(advanced);
    expect(advanced).toHaveAttribute("aria-expanded", "false");
  });

  it("says on the closed section how many of its answers are set", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    const advanced = screen.getByRole("button", { name: /^Advanced/ });
    await user.click(advanced);
    await user.type(screen.getByLabelText(/Only these paths/), "docs/report.odt");
    await user.click(advanced);
    // A hidden path selection still narrows the restore; it must not be invisible.
    expect(advanced).toHaveTextContent("1 set");
  });

  it("commits an overwrite with the destructive button, and anything else with the primary", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    const confirm = screen.getByRole("button", { name: "Create the restore" });
    expect(confirm).toHaveClass("button--primary");
    await user.click(screen.getByRole("radio", { name: /Overwrite them/ }));
    expect(confirm).toHaveClass("button--danger");
    expect(document.querySelectorAll(".button--primary")).toHaveLength(0);
  });

  it("does not explain the flag kopia is passed", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog namespace="media" />);
    await open();
    const panel = screen.getByRole("group", { name: "Restore" });
    expect(panel).not.toHaveTextContent("overwrite-files");
    // What an overwrite costs is still said, on the answer itself.
    expect(panel).toHaveTextContent("what is there now is gone");
  });
});

describe("RestoreDialog — with no namespace chosen (all namespaces)", () => {
  it("asks for the namespace, and will not send without one", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog />);
    const user = await open();
    await typeOption(user, "Snapshot", "nightly-1");
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(screen.getByRole("radio", { name: /Leave existing files alone/ }));
    const confirm = screen.getByRole("button", { name: "Create the restore" });
    expect(confirm).toHaveAttribute("data-reason", expect.stringContaining("Choose the namespace"));
    await typeOption(user, "Namespace", "media");
    // The destination moved, so the overwrite answer is asked for it again.
    await user.click(screen.getByRole("radio", { name: /Leave existing files alone/ }));
    await waitFor(() => {
      expect(confirm).not.toHaveAttribute("aria-disabled");
    });
    await user.click(confirm);
    expect(sentBody(RESTORE)).toMatchObject({ namespace: "media" });
  });

  it("takes the namespace of the snapshot that is picked, until one is chosen", async () => {
    mockApi({ ...SNAPSHOTS, [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog />);
    const user = await open();
    await pickOption(user, "Snapshot", "billing/ledger-7");
    expect(screen.getByLabelText("Namespace")).toHaveTextContent("billing");
    await finish(user);
    expect(sentBody(RESTORE)).toMatchObject({
      namespace: "billing",
      source: { snapshotRef: { name: "ledger-7", namespace: "billing" } },
    });
  });

  it("judges the permission in the namespace that was chosen", async () => {
    mockApi({
      "/api/v1/me": (url) =>
        jsonResponse({
          ...ME,
          can: { ...ME.can, createRestores: url.searchParams.get("namespace") !== "billing" },
        }),
      [RESTORE]: jsonResponse(receipt),
    });
    renderWithClient(<RestoreDialog />);
    const user = await open();
    await typeOption(user, "Snapshot", "nightly-1");
    await typeOption(user, "Namespace", "billing");
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(screen.getByRole("radio", { name: /Leave existing files alone/ }));
    const confirm = screen.getByRole("button", { name: "Create the restore" });
    await waitFor(() => {
      expect(confirm).toHaveAttribute(
        "data-reason",
        expect.stringContaining("Restore is not permitted for alice in namespace billing"),
      );
    });
  });

  it("opens on the snapshot it was mounted for, in that snapshot's namespace", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog snapshot={{ namespace: "media", name: "nightly-29" }} />);
    const user = await open();
    const panel = screen.getByRole("group", { name: "Restore" });
    expect(within(panel).getByLabelText("Snapshot")).toHaveTextContent("nightly-29");
    expect(within(panel).getByLabelText("Namespace")).toHaveTextContent("media");
    await finish(user);
    const expected: RestoreBody = {
      namespace: "media",
      source: { snapshotRef: { name: "nightly-29", namespace: "media" } },
      target: { pvcRef: { name: "data" } },
      overwrite: false,
    };
    expect(sentBody(RESTORE)).toEqual(expected);
  });
});
