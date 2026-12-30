import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { ActionReceipt, Problem } from "../../api/types";
import {
  calledPaths,
  jsonResponse,
  mockApi,
  pickOption,
  problemResponse,
  renderWithClient,
  sentBody,
  typeOption,
} from "../../test-utils";
import { RestoreDialog } from "./RestoreDialog";

const RESTORE = "/api/v1/actions/restore";

const receipt: ActionReceipt = {
  kind: "Restore",
  created: [{ namespace: "media", name: "recover-db" }],
  requestedAt: null,
  note: null,
};

const refused: Problem = {
  type: "urn:kopiur:problem:invalid",
  title: "Invalid",
  status: 422,
  detail: "The claim does not exist.",
  what: "The claim does not exist.",
  why: "No PVC named data in media.",
  fix: "name a claim that exists",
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

async function fromPolicy(user: ReturnType<typeof userEvent.setup>, steps: string) {
  await pickOption(user, "Restore from", "The latest snapshot of a policy");
  await typeOption(user, "Policy", "nightly");
  await user.click(screen.getByRole("button", { name: /^Advanced/ }));
  await user.type(screen.getByLabelText("Steps back (optional)"), steps);
  await user.type(screen.getByLabelText("Claim name"), "data");
  await user.click(screen.getByRole("radio", { name: /Leave existing files alone/ }));
}

describe("RestoreDialog — Steps back", () => {
  it.each(["-1", "one", "2abc"])(
    "blocks the confirm on %j with the reason, and sends nothing",
    async (steps) => {
      mockApi({ [RESTORE]: jsonResponse(receipt) });
      renderWithClient(<RestoreDialog namespace="media" />);
      const user = await open();
      await fromPolicy(user, steps);
      const confirm = screen.getByRole("button", { name: "Create the restore" });
      expect(confirm).toHaveAttribute("aria-disabled", "true");
      expect(confirm).toHaveAttribute(
        "data-reason",
        expect.stringContaining("Steps back must be a whole number"),
      );
      // Said at the field too, which is marked invalid.
      const field = screen.getByLabelText("Steps back (optional)");
      expect(field).toHaveAttribute("aria-invalid", "true");
      expect(field).toHaveAccessibleDescription(/whole number/);
      await user.click(confirm);
      expect(calledPaths()).not.toContain(RESTORE);
    },
  );

  it("unblocks once the answer is a whole number", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    await fromPolicy(user, "2abc");
    const field = screen.getByLabelText("Steps back (optional)");
    await user.clear(field);
    await user.type(field, "3");
    expect(field).not.toHaveAttribute("aria-invalid");
    await user.click(screen.getByRole("button", { name: "Create the restore" }));
    expect(sentBody(RESTORE)).toMatchObject({ source: { fromPolicy: { offset: 3 } } });
  });
});

describe("RestoreDialog — after it is sent", () => {
  it("forgets every answer once the restore is accepted: the next one is asked afresh", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    await typeOption(user, "Snapshot", "nightly-1");
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(screen.getByRole("radio", { name: /Overwrite them/ }));
    await user.click(screen.getByRole("button", { name: "Create the restore" }));
    await waitFor(() => {
      expect(calledPaths()).toContain(RESTORE);
    });
    await user.click(await screen.findByRole("button", { name: "Restore" }));
    await waitFor(() => {
      expect(screen.getByRole("radio", { name: /Overwrite them/ })).not.toBeChecked();
    });
    expect(screen.getByRole("radio", { name: /Leave existing files alone/ })).not.toBeChecked();
    expect(screen.getByLabelText("Claim name")).toHaveValue("");
    expect(screen.getByRole("button", { name: "Create the restore" })).toHaveAttribute(
      "aria-disabled",
      "true",
    );
  });

  it("keeps a snapshot it was opened for, after forgetting the rest", async () => {
    mockApi({ [RESTORE]: jsonResponse(receipt) });
    renderWithClient(
      <RestoreDialog namespace="media" snapshot={{ namespace: "media", name: "nightly-1" }} />,
    );
    const user = await open();
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(screen.getByRole("radio", { name: /Overwrite them/ }));
    await user.click(screen.getByRole("button", { name: "Create the restore" }));
    await user.click(await screen.findByRole("button", { name: "Restore" }));
    await waitFor(() => {
      expect(screen.getByRole("radio", { name: /Overwrite them/ })).not.toBeChecked();
    });
    expect(screen.getByLabelText("Snapshot")).toHaveTextContent("nightly-1");
  });

  it("keeps every answer when the restore is refused, so it can be corrected and sent again", async () => {
    mockApi({ [RESTORE]: problemResponse(refused) });
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = await open();
    await typeOption(user, "Snapshot", "nightly-1");
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(screen.getByRole("radio", { name: /Overwrite them/ }));
    await user.click(screen.getByRole("button", { name: "Create the restore" }));
    expect(await screen.findByText("The claim does not exist.")).toBeInTheDocument();
    await user.click(await screen.findByRole("button", { name: "Restore" }));
    expect(screen.getByRole("radio", { name: /Overwrite them/ })).toBeChecked();
    expect(screen.getByLabelText("Claim name")).toHaveValue("data");
    expect(screen.getByLabelText("Snapshot")).toHaveTextContent("nightly-1");
  });
});
