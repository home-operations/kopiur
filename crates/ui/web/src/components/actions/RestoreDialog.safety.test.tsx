import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { type ReactElement, useState } from "react";
import { describe, expect, it } from "vitest";

import type { ActionReceipt, RestoreBody } from "../../api/types";
import {
  ME,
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

const page = (...items: ReturnType<typeof row>[]) =>
  jsonResponse({ items, total: items.length, offset: 0, limit: 200 });

type User = ReturnType<typeof userEvent.setup>;

/** Shows `first`, then `second` in the same place — as a page whose scope changes does. */
function Swap({ first, second }: { first: ReactElement; second: ReactElement }) {
  const [swapped, setSwapped] = useState(false);
  return (
    <>
      <button
        type="button"
        onClick={() => {
          setSwapped(true);
        }}
      >
        swap
      </button>
      {swapped ? second : first}
    </>
  );
}

async function open(): Promise<User> {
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

describe("RestoreDialog — it says what will be written where", () => {
  it("states source, destination and the overwrite answer in one sentence, on a scoped page too", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    // Nothing answered: nothing is claimed, and the destination namespace is still named.
    expect(summary()).toHaveTextContent("a source not chosen yet");
    expect(summary()).toHaveTextContent("a claim in media not named yet");
    expect(summary()).toHaveTextContent("Whether existing files are overwritten is not answered");
    await typeOption(user, "Snapshot", "nightly-1");
    await user.type(screen.getByLabelText("Claim name"), "data");
    expect(summary()).toHaveTextContent("Restores snapshot media/nightly-1 into media/data.");
    await user.click(screen.getByRole("radio", { name: /Leave existing files alone/ }));
    expect(summary()).toHaveTextContent("Existing files are left alone.");
    await user.click(screen.getByRole("radio", { name: /Overwrite them/ }));
    expect(summary()).toHaveTextContent("Existing files are overwritten.");
  });

  it("forgets every answer when the page's namespace changes under it", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(
      <Swap
        first={<RestoreDialog namespace="media" />}
        second={<RestoreDialog namespace="billing" />}
      />,
    );
    const user = await open();
    await typeOption(user, "Snapshot", "nightly-1");
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(screen.getByRole("radio", { name: /Overwrite them/ }));
    expect(summary()).toHaveTextContent("media/nightly-1 into media/data");

    await user.click(screen.getByRole("button", { name: "swap" }));
    // A form answered for media must never be one click from writing into billing.
    expect(screen.queryByRole("button", { name: "Create the restore" })).toBeNull();
    await user.click(await screen.findByRole("button", { name: "Restore" }));
    expect(screen.getByLabelText("Claim name")).toHaveValue("");
    expect(screen.getByRole("radio", { name: /Overwrite them/ })).not.toBeChecked();
    expect(summary()).toHaveTextContent("a claim in billing not named yet");
    expect(summary()).not.toHaveTextContent("media");
    expect(calledPaths()).not.toContain(RESTORE);
  });

  it("forgets every answer when it is pointed at another snapshot", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(
      <Swap
        first={<RestoreDialog snapshot={{ namespace: "media", name: "nightly-1" }} />}
        second={<RestoreDialog snapshot={{ namespace: "billing", name: "ledger-7" }} />}
      />,
    );
    const user = await open();
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(screen.getByRole("radio", { name: /Overwrite them/ }));
    await user.click(screen.getByRole("button", { name: "swap" }));
    await user.click(await screen.findByRole("button", { name: "Restore" }));
    expect(screen.getByLabelText("Snapshot")).toHaveTextContent("billing/ledger-7");
    expect(screen.getByLabelText("Claim name")).toHaveValue("");
    expect(screen.getByRole("radio", { name: /Overwrite them/ })).not.toBeChecked();
  });
});

describe("RestoreDialog — a source in another namespace", () => {
  const SNAPSHOTS = {
    "/api/v1/snapshots": page(
      row({ namespace: "media", name: "nightly-1" }),
      row({ namespace: "billing", name: "ledger-7" }),
    ),
  };

  it("shows the picked snapshot as namespace/name", async () => {
    mockApi({ ...SNAPSHOTS, [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog />);
    const user = await open();
    await pickOption(user, "Snapshot", "billing/ledger-7");
    expect(screen.getByLabelText("Snapshot")).toHaveTextContent("billing/ledger-7");
  });

  it("moves a destination nobody chose along with the snapshot that is picked", async () => {
    mockApi({ ...SNAPSHOTS, [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog snapshot={{ namespace: "media", name: "nightly-1" }} />);
    const user = await open();
    expect(screen.getByLabelText("Namespace")).toHaveTextContent("media");
    await pickOption(user, "Snapshot", "billing/ledger-7");
    // Inherited from the first snapshot, not chosen: it follows the new one.
    expect(screen.getByLabelText("Namespace")).toHaveTextContent("billing");
    await user.type(screen.getByLabelText("Claim name"), "data");
    expect(summary()).toHaveTextContent("Restores snapshot billing/ledger-7 into billing/data.");
    expect(summary()).not.toHaveTextContent("different namespace");
  });

  it("keeps a destination that was chosen, and says the two namespaces differ", async () => {
    mockApi({ ...SNAPSHOTS, [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog />);
    const user = await open();
    await typeOption(user, "Namespace", "staging");
    await pickOption(user, "Snapshot", "billing/ledger-7");
    expect(screen.getByLabelText("Namespace")).toHaveTextContent("staging");
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(screen.getByRole("radio", { name: /Leave existing files alone/ }));
    expect(summary()).toHaveTextContent("Restores snapshot billing/ledger-7 into staging/data.");
    expect(summary()).toHaveTextContent(
      "The source is in billing and the restore writes into staging: a different namespace.",
    );
    await waitFor(() => {
      expect(confirm()).not.toHaveAttribute("aria-disabled");
    });
    await user.click(confirm());
    const expected: RestoreBody = {
      namespace: "staging",
      source: { snapshotRef: { name: "ledger-7", namespace: "billing" } },
      target: { pvcRef: { name: "data" } },
      overwrite: false,
    };
    expect(sentBody(RESTORE)).toEqual(expected);
  });
});

describe("RestoreDialog — typed text and Enter", () => {
  it("never takes the only partial match: db-1 does not become db-10", async () => {
    mockApi({
      "/api/v1/snapshots": page(row({ namespace: "media", name: "db-10" })),
      [RESTORE]: jsonResponse(receipt),
    });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    await user.click(screen.getByLabelText("Snapshot"));
    const list = screen.getByRole("dialog", { name: "Choose the snapshot" });
    await within(list).findByRole("button", { name: /db-10/ });
    await user.type(within(list).getByRole("searchbox"), "db-1{Enter}");
    expect(screen.getByLabelText("Snapshot")).toHaveTextContent(/^db-1$/);
    expect(summary()).toHaveTextContent("media/db-1 ");
    expect(summary()).not.toHaveTextContent("db-10");
  });

  it("refuses a name that is in several namespaces, and asks which", async () => {
    mockApi({
      "/api/v1/snapshots": page(
        row({ namespace: "media", name: "db-1" }),
        row({ namespace: "billing", name: "db-1" }),
      ),
      [RESTORE]: jsonResponse(receipt),
    });
    renderWithClient(<RestoreDialog />);
    const user = await open();
    await user.click(screen.getByLabelText("Snapshot"));
    const list = screen.getByRole("dialog", { name: "Choose the snapshot" });
    await within(list).findByRole("button", { name: /billing\/db-1/ });
    await user.type(within(list).getByRole("searchbox"), "db-1{Enter}");
    expect(within(list).getByRole("alert")).toHaveTextContent(
      "db-1 is listed more than once (media/db-1, billing/db-1). Pick one, or type it in full.",
    );
    // Nothing was chosen, and the list is still open to choose from.
    expect(screen.getByLabelText("Snapshot")).toHaveTextContent("Choose a snapshot");
    await user.click(within(list).getByRole("button", { name: /billing\/db-1/ }));
    expect(screen.getByLabelText("Snapshot")).toHaveTextContent("billing/db-1");
  });

  it("takes the one listed snapshot with exactly that name, with its namespace", async () => {
    mockApi({
      "/api/v1/snapshots": page(
        row({ namespace: "media", name: "db-1" }),
        row({ namespace: "media", name: "db-10" }),
      ),
      [RESTORE]: jsonResponse(receipt),
    });
    renderWithClient(<RestoreDialog />);
    const user = await open();
    await user.click(screen.getByLabelText("Snapshot"));
    const list = screen.getByRole("dialog", { name: "Choose the snapshot" });
    await within(list).findByRole("button", { name: /db-10/ });
    await user.type(within(list).getByRole("searchbox"), "db-1{Enter}");
    expect(screen.getByLabelText("Snapshot")).toHaveTextContent("media/db-1");
  });

  it("takes a typed destination namespace exactly, never its only partial match", async () => {
    mockApi({
      "/api/v1/namespaces": jsonResponse([{ name: "prod-eu", objects: 3 }]),
      [RESTORE]: jsonResponse(receipt),
    });
    renderWithClient(<RestoreDialog />);
    const user = await open();
    await user.click(screen.getByLabelText("Namespace"));
    const list = screen.getByRole("dialog", { name: "Choose the namespace" });
    await within(list).findByRole("button", { name: /prod-eu/ });
    await user.type(within(list).getByRole("searchbox"), "prod{Enter}");
    expect(screen.getByLabelText("Namespace")).toHaveTextContent(/^prod$/);
  });
});

describe("RestoreDialog — what it promises and whom it lets in", () => {
  it("does not promise that a new claim loses nothing when one of that name may exist", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    await pickOption(user, "Restore into", "A new claim");
    const panel = screen.getByRole("group", { name: "Restore" });
    expect(panel).not.toHaveTextContent("nothing in it can be lost");
    expect(panel).toHaveTextContent(
      "If a claim with this name already exists, the restore writes into it",
    );
    await user.type(screen.getByLabelText("New claim name"), "fresh");
    await user.type(screen.getByLabelText("Size"), "1Gi");
    expect(summary()).toHaveTextContent(
      "into media/fresh, a claim of 1Gi the operator creates if none of that name exists.",
    );
  });

  it("opens from a snapshot whose namespace refuses restores, and judges the destination", async () => {
    mockApi({
      "/api/v1/me": (url) =>
        jsonResponse({
          ...ME,
          can: { ...ME.can, createRestores: url.searchParams.get("namespace") === "staging" },
        }),
      [RESTORE]: jsonResponse(receipt),
    });
    renderWithClient(<RestoreDialog snapshot={{ namespace: "prod", name: "db-1" }} />);
    const user = await open();
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(screen.getByRole("radio", { name: /Leave existing files alone/ }));
    await waitFor(() => {
      expect(confirm()).toHaveAttribute(
        "data-reason",
        expect.stringContaining("Restore is not permitted for alice in namespace prod"),
      );
    });
    await typeOption(user, "Namespace", "staging");
    // A new destination: what happens to its files is asked again.
    expect(confirm()).toHaveAttribute("data-reason", expect.stringContaining("no neutral answer"));
    await user.click(screen.getByRole("radio", { name: /Leave existing files alone/ }));
    await waitFor(() => {
      expect(confirm()).not.toHaveAttribute("aria-disabled");
    });
    await user.click(confirm());
    expect(sentBody(RESTORE)).toMatchObject({
      namespace: "staging",
      source: { snapshotRef: { name: "db-1", namespace: "prod" } },
    });
  });
});
