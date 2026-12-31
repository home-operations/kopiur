import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { ActionReceipt } from "../../api/types";
import {
  calledPaths,
  jsonResponse,
  mockApi,
  pickOption,
  renderWithClient,
  sentBody,
  typeOption,
} from "../../test-utils";
import { row } from "../drawer/snapshot/SnapshotDrawer.test-utils";
import { RestoreDialog } from "./RestoreDialog";

const RESTORE = "/api/v1/actions/restore";
const receipt: ActionReceipt = { kind: "Restore", created: [], requestedAt: null, note: null };

const LISTS = {
  "/api/v1/snapshots": jsonResponse({
    items: [row({ namespace: "media", name: "a" }), row({ namespace: "billing", name: "b" })],
    total: 2,
    offset: 0,
    limit: 200,
  }),
  "/api/v1/policies": jsonResponse([{ namespace: "billing", name: "ledger", repositories: [] }]),
  [RESTORE]: jsonResponse(receipt),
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

const summary = () => screen.getByRole("status", { name: "What this restore does" });
const confirm = () => screen.getByRole("button", { name: "Create the restore" });
const overwrite = () => screen.getByRole("radio", { name: /Overwrite them/ });
const keep = () => screen.getByRole("radio", { name: /Leave existing files alone/ });

describe("RestoreDialog — the overwrite answer belongs to one destination", () => {
  it("is asked again when a newly picked snapshot moves the destination to another namespace", async () => {
    mockApi(LISTS);
    renderWithClient(<RestoreDialog snapshot={{ namespace: "media", name: "a" }} />);
    const user = await open();
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(overwrite());
    expect(summary()).toHaveTextContent("into media/data. Existing files are overwritten.");

    await pickOption(user, "Snapshot", "billing/b");
    // "Overwrite" was said of media/data. billing/data has not been asked about.
    expect(summary()).toHaveTextContent("Restores snapshot billing/b into billing/data.");
    expect(overwrite()).not.toBeChecked();
    expect(keep()).not.toBeChecked();
    expect(summary()).toHaveTextContent("Whether existing files are overwritten is not answered");
    expect(confirm()).toHaveAttribute("data-reason", expect.stringContaining("no neutral answer"));
    await user.click(confirm());
    expect(calledPaths()).not.toContain(RESTORE);
  });

  it("is asked again when the namespace is chosen, and when the kind of target changes", async () => {
    mockApi(LISTS);
    renderWithClient(<RestoreDialog snapshot={{ namespace: "media", name: "a" }} />);
    const user = await open();
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(overwrite());
    await typeOption(user, "Namespace", "billing");
    expect(overwrite()).not.toBeChecked();
    await user.click(overwrite());
    await pickOption(user, "Restore into", "A new claim");
    expect(overwrite()).not.toBeChecked();
  });

  it("is asked again once when the claim is renamed, and typing on is not fought", async () => {
    mockApi(LISTS);
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    await typeOption(user, "Snapshot", "a");
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(overwrite());
    await user.type(screen.getByLabelText("Claim name"), "2");
    expect(overwrite()).not.toBeChecked();
    // Answered again mid-word, it holds for what is typed next only until the name moves again.
    await user.click(keep());
    await user.click(screen.getByRole("button", { name: /^Advanced/ }));
    await user.type(screen.getByLabelText("Restore name (optional)"), "recover");
    expect(keep()).toBeChecked();
    await user.click(confirm());
    expect(sentBody(RESTORE)).toMatchObject({
      namespace: "media",
      target: { pvcRef: { name: "data2" } },
      overwrite: false,
    });
  });
});

describe("RestoreDialog — a destination nobody chose, when the kind of source changes", () => {
  it("is re-derived from the source that is now active", async () => {
    mockApi(LISTS);
    renderWithClient(<RestoreDialog />);
    const user = await open();
    await pickOption(user, "Snapshot", "media/a");
    expect(screen.getByLabelText("Namespace")).toHaveTextContent("media");
    await pickOption(user, "Restore from", "The latest snapshot of a policy");
    // No policy is chosen yet: media was the snapshot's, and is not kept for it.
    expect(screen.getByLabelText("Namespace")).toHaveTextContent("Choose a namespace");
    await pickOption(user, "Policy", "billing/ledger");
    expect(screen.getByLabelText("Namespace")).toHaveTextContent("billing");
    await pickOption(user, "Restore from", "A snapshot");
    expect(screen.getByLabelText("Namespace")).toHaveTextContent("media");
  });

  it("says a policy's step back and instant in the sentence that is confirmed", async () => {
    mockApi(LISTS);
    renderWithClient(<RestoreDialog />);
    const user = await open();
    await pickOption(user, "Restore from", "The latest snapshot of a policy");
    await pickOption(user, "Policy", "billing/ledger");
    await user.click(screen.getByRole("button", { name: /^Advanced/ }));
    await user.type(screen.getByLabelText("Steps back (optional)"), "2");
    await user.type(screen.getByLabelText("As of (optional)"), "2026-09-08T02:00:00Z");
    expect(summary()).toHaveTextContent(
      "Restores the snapshot 2 steps before the latest of policy billing/ledger as of 2026-09-08T02:00:00Z into",
    );
    expect(summary()).not.toHaveTextContent("the latest snapshot of");
  });
});
