import { waitFor, within } from "@testing-library/react";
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

  it("stays visible and says why when restores are not permitted here", async () => {
    mockApi({
      [PATH]: jsonResponse(detail()),
      "/api/v1/me": jsonResponse(meWithout("createRestores")),
    });
    mountApp(OPEN);
    const trigger = await within(await foot()).findByRole("button", { name: "Restore" });
    await waitFor(() => {
      expect(trigger).toHaveAttribute(
        "data-reason",
        expect.stringContaining("Restore is not permitted for alice in namespace media"),
      );
    });
    expect(trigger).toHaveAttribute("aria-disabled", "true");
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
