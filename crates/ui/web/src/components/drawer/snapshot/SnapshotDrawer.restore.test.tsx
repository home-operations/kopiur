import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { RestoreBody } from "../../../api/types";
import { jsonResponse, mockApi, mountApp, notifications, sentBody } from "../../../test-utils";
import { detail, foot, meWithout, OPEN, PATH, row } from "./SnapshotDrawer.test-utils";

const RESTORE = "/api/v1/actions/restore";
const receipt = {
  kind: "Restore",
  created: [{ namespace: "media", name: "restore-nightly-29" }],
  requestedAt: null,
  note: null,
};

describe("Snapshot drawer — Restore", () => {
  it("restores this snapshot: prefilled, into its own namespace, with overwrite still asked", async () => {
    mockApi({ [PATH]: jsonResponse(detail()), [RESTORE]: jsonResponse(receipt, 201) });
    mountApp(OPEN);
    const user = userEvent.setup();
    const bar = await foot();
    const trigger = await within(bar).findByRole("button", { name: "Restore" });
    await waitFor(() => {
      expect(trigger).not.toHaveAttribute("aria-disabled");
    });
    await user.click(trigger);
    const form = within(bar).getByRole("dialog", { name: "Restore" });
    expect(within(form).getByLabelText("Snapshot")).toHaveTextContent("nightly-29");
    expect(within(form).getByLabelText("Namespace")).toHaveTextContent("media");
    // Never defaulted, even on a form that knows everything else.
    const confirm = within(form).getByRole("button", { name: "Create the restore" });
    await user.type(within(form).getByLabelText("Claim name"), "data");
    expect(confirm).toHaveAttribute("data-reason", expect.stringContaining("no neutral answer"));
    await user.click(within(form).getByRole("radio", { name: /Leave existing files alone/ }));
    await user.click(confirm);
    const expected: RestoreBody = {
      namespace: "media",
      source: { snapshotRef: { name: "nightly-29", namespace: "media" } },
      target: { pvcRef: { name: "data" } },
      overwrite: false,
    };
    expect(sentBody(RESTORE)).toEqual(expected);
    // The answer names the restore that was created, as a way to it.
    expect(
      await within(await notifications()).findByRole("link", { name: /restore-nightly-29/ }),
    ).toBeInTheDocument();
  });

  it("opens where restores are not permitted, and holds the confirm for that destination", async () => {
    mockApi({
      [PATH]: jsonResponse(detail()),
      "/api/v1/me": jsonResponse(meWithout("createRestores")),
    });
    mountApp(OPEN);
    const user = userEvent.setup();
    const bar = await foot();
    // Someone who may restore elsewhere must be able to open it from here.
    const trigger = await within(bar).findByRole("button", { name: "Restore" });
    expect(trigger).not.toHaveAttribute("aria-disabled");
    await user.click(trigger);
    const form = within(bar).getByRole("dialog", { name: "Restore" });
    await user.type(within(form).getByLabelText("Claim name"), "data");
    await user.click(within(form).getByRole("radio", { name: /Leave existing files alone/ }));
    const confirm = within(form).getByRole("button", { name: "Create the restore" });
    await waitFor(() => {
      expect(confirm).toHaveAttribute(
        "data-reason",
        expect.stringContaining("Restore is not permitted for alice in namespace media"),
      );
    });
    await user.click(confirm);
    expect(() => sentBody(RESTORE)).toThrow(/no request/);
  });

  it("is a new form when the drawer walks to another snapshot: A's answers never reach B", async () => {
    const other = "/api/v1/snapshots/billing/ledger-7";
    mockApi({
      [PATH]: jsonResponse(detail()),
      [other]: jsonResponse(detail({ row: row({ namespace: "billing", name: "ledger-7" }) })),
      [RESTORE]: jsonResponse(receipt, 201),
    });
    const { router } = mountApp(OPEN);
    const user = userEvent.setup();
    let bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: "Restore" }));
    let form = within(bar).getByRole("dialog", { name: "Restore" });
    await user.type(within(form).getByLabelText("Claim name"), "data");
    await user.click(within(form).getByRole("radio", { name: /Overwrite them/ }));

    await router.navigate({ to: "/doctor", search: { inspect: "snapshot/billing/ledger-7" } });
    await screen.findByText(/ledger-7/);
    bar = await foot();
    // Not left open over the next snapshot, and nothing carried into it.
    await waitFor(() => {
      expect(within(bar).queryByRole("dialog", { name: "Restore" })).toBeNull();
    });
    await user.click(await within(bar).findByRole("button", { name: "Restore" }));
    form = within(bar).getByRole("dialog", { name: "Restore" });
    expect(within(form).getByLabelText("Snapshot")).toHaveTextContent("billing/ledger-7");
    expect(within(form).getByLabelText("Namespace")).toHaveTextContent("billing");
    expect(within(form).getByLabelText("Claim name")).toHaveValue("");
    expect(within(form).getByRole("radio", { name: /Overwrite them/ })).not.toBeChecked();
    expect(
      within(form).getByRole("status", { name: "What this restore does" }),
    ).not.toHaveTextContent("media");
  });

  it("closes an open delete question when the drawer walks to a snapshot it already holds", async () => {
    const other = "/api/v1/snapshots/billing/ledger-7";
    mockApi({
      [PATH]: jsonResponse(detail()),
      [other]: jsonResponse(detail({ row: row({ namespace: "billing", name: "ledger-7" }) })),
    });
    const { router } = mountApp("/doctor?inspect=snapshot/billing/ledger-7");
    const walk = (inspect: string) => router.navigate({ to: "/doctor", search: { inspect } });
    const user = userEvent.setup();
    // Both details are read once, so the walk back swaps the drawer's body
    // without a loading state in between — the case where nothing remounts.
    await within(await foot()).findByRole("button", { name: /^Delete/ });
    await walk("snapshot/media/nightly-29");
    await screen.findByRole("status", { name: "Snapshot verdict" });
    await waitFor(() => {
      expect(document.querySelector(".side-panel")).toHaveTextContent("nightly-29");
    });
    await user.click(await within(await foot()).findByRole("button", { name: /^Delete/ }));
    // `foot()` looks for the one dialog; with a question open there are two.
    const bar = () => {
      const node = document.querySelector<HTMLElement>(".side-panel__foot");
      if (node === null) throw new Error("no action bar");
      return node;
    };
    expect(within(bar()).getByRole("dialog", { name: "Delete" })).toHaveTextContent(
      "media/nightly-29",
    );
    await walk("snapshot/billing/ledger-7");
    await waitFor(() => {
      expect(document.querySelector(".side-panel__title, .side-panel")).toHaveTextContent(
        "ledger-7",
      );
    });
    // A's question must not stay open over B, one click from deleting B.
    expect(within(bar()).queryByRole("dialog", { name: "Delete" })).toBeNull();
  });

  it.each([
    ["failed", "Failed"],
    ["running", "Running"],
  ] as const)(
    "is refused for a %s snapshot, which holds nothing to restore",
    async (phase, word) => {
      mockApi({
        [PATH]: jsonResponse(detail({ row: row({ phase, kopiaSnapshotId: null }) })),
      });
      mountApp(OPEN);
      const trigger = await within(await foot()).findByRole("button", { name: "Restore" });
      expect(trigger).toHaveAttribute("aria-disabled", "true");
      expect(trigger).toHaveAttribute(
        "data-reason",
        `nightly-29 is ${word} and recorded no kopia snapshot, so there is nothing to restore from it.`,
      );
    },
  );

  it("keeps one question open at a time in the foot", async () => {
    mockApi({ [PATH]: jsonResponse(detail()) });
    mountApp(OPEN);
    const user = userEvent.setup();
    const bar = await foot();
    const trigger = await within(bar).findByRole("button", { name: "Restore" });
    await waitFor(() => {
      expect(trigger).not.toHaveAttribute("aria-disabled");
    });
    await user.click(trigger);
    expect(within(bar).getByRole("dialog", { name: "Restore" })).toBeInTheDocument();
    await user.click(within(bar).getByRole("button", { name: /^Delete/ }));
    expect(within(bar).queryByRole("dialog", { name: "Restore" })).toBeNull();
    expect(within(bar).getByRole("dialog", { name: "Delete" })).toBeInTheDocument();
  });
});
