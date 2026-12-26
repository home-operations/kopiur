import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { describe, expect, it } from "vitest";

import type { ActionReceipt, SnapshotRow } from "../../api/types";
import {
  calledPaths,
  jsonResponse,
  mockApi,
  pickOption,
  renderWithClient,
  sentBody,
} from "../../test-utils";
import { SnapshotActions } from "../SnapshotActions";
import { SnapshotNowDialog } from "./SnapshotNowDialog";
import { SuspendToggle } from "./SuspendToggle";

/**
 * Every confirmation here sits over data that is re-read every few seconds.
 * What a click on "confirm" does must be what the panel said when it was
 * opened — never what a poll turned it into a moment before the click.
 */
const SUSPEND = "/api/v1/actions/suspend";
const SNAPSHOT_NOW = "/api/v1/actions/snapshot-now";
const receipt: ActionReceipt = { kind: "X", created: [], requestedAt: null, note: null };

/** A button standing in for a poll: each press hands the control its next props. */
function Live<T>({
  states,
  children,
}: {
  states: readonly T[];
  children: (state: T) => React.ReactNode;
}) {
  const [at, setAt] = useState(0);
  const state = states[Math.min(at, states.length - 1)] as T;
  return (
    <>
      <button
        type="button"
        onMouseDown={(event) => {
          // A poll is not a click outside the panel: it must not dismiss it.
          event.stopPropagation();
          event.preventDefault();
        }}
        onClick={() => {
          setAt((n) => n + 1);
        }}
      >
        poll
      </button>
      {children(state)}
    </>
  );
}

async function ready(name: string | RegExp) {
  const trigger = await screen.findByRole("button", { name });
  await waitFor(() => {
    expect(trigger).not.toHaveAttribute("aria-disabled");
  });
  return trigger;
}

const toggle = (suspended: boolean) => (
  <SuspendToggle
    kind="policy"
    name="nightly"
    namespace="media"
    suspended={suspended}
    consequence="no schedule will fire it"
  />
);

describe("SuspendToggle over data that changes", () => {
  it("does not turn an open Suspend into a Resume when a poll finds it already suspended", async () => {
    mockApi({ [SUSPEND]: jsonResponse(receipt) });
    renderWithClient(<Live states={[false, true]}>{toggle}</Live>);
    const user = userEvent.setup();
    await user.click(await ready("Suspend"));
    await user.click(screen.getByRole("button", { name: "poll" }));
    // Still the question that was opened — and now with nothing left to do.
    expect(screen.getByRole("dialog", { name: "Suspend" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Resume nightly" })).toBeNull();
    expect(screen.getByRole("dialog")).toHaveTextContent(/nightly is already suspended/);
    const confirm = screen.getByRole("button", { name: "Suspend nightly" });
    expect(confirm).toHaveAttribute("aria-disabled", "true");
    expect(confirm).toHaveAttribute("data-reason", expect.stringContaining("already suspended"));
    await user.click(confirm);
    expect(calledPaths()).not.toContain(SUSPEND);
  });

  it("does not turn an open Resume into a Suspend either", async () => {
    mockApi({ [SUSPEND]: jsonResponse(receipt) });
    renderWithClient(<Live states={[true, false]}>{toggle}</Live>);
    const user = userEvent.setup();
    await user.click(await ready("Resume"));
    await user.click(screen.getByRole("button", { name: "poll" }));
    expect(screen.queryByRole("button", { name: "Suspend nightly" })).toBeNull();
    const confirm = screen.getByRole("button", { name: "Resume nightly" });
    expect(confirm).toHaveAttribute("data-reason", expect.stringContaining("already running"));
    await user.click(confirm);
    expect(calledPaths()).not.toContain(SUSPEND);
  });

  it("sends what was asked when the state flips and flips back", async () => {
    mockApi({ [SUSPEND]: jsonResponse(receipt) });
    renderWithClient(<Live states={[false, true, false]}>{toggle}</Live>);
    const user = userEvent.setup();
    await user.click(await ready("Suspend"));
    await user.click(screen.getByRole("button", { name: "poll" }));
    await user.click(screen.getByRole("button", { name: "poll" }));
    await user.click(screen.getByRole("button", { name: "Suspend nightly" }));
    expect(sentBody(SUSPEND)).toMatchObject({ suspend: true });
  });

  it("offers the other action once the question is closed and reopened", async () => {
    mockApi({ [SUSPEND]: jsonResponse(receipt) });
    renderWithClient(<Live states={[false, true]}>{toggle}</Live>);
    const user = userEvent.setup();
    await user.click(await ready("Suspend"));
    await user.click(screen.getByRole("button", { name: "poll" }));
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await user.click(await ready("Resume"));
    await user.click(screen.getByRole("button", { name: "Resume nightly" }));
    expect(sentBody(SUSPEND)).toMatchObject({ suspend: false });
  });
});

describe("deleting a snapshot whose deletion policy changes", () => {
  const row = (deletionPolicy: string): SnapshotRow => ({
    namespace: "media",
    name: "nightly-1",
    phase: "succeeded",
    policy: "nightly",
    pinned: false,
    deletionPolicy,
  });
  const DELETE = "/api/v1/snapshots/media/nightly-1";

  it("holds the confirm when the consequence became a different one after it was opened", async () => {
    mockApi({ [DELETE]: jsonResponse(receipt) });
    renderWithClient(
      <Live states={[row("Retain"), row("Delete")]}>{(r) => <SnapshotActions row={r} />}</Live>,
    );
    const user = userEvent.setup();
    await user.click(await ready("Delete"));
    expect(screen.getByRole("dialog")).toHaveTextContent(/stays in the repository/);
    await user.click(screen.getByRole("button", { name: "poll" }));
    // The panel shows what is true now…
    expect(screen.getByRole("dialog")).toHaveTextContent(/deleted from the repository too/);
    // …but what was agreed to was something else.
    const confirm = screen.getByRole("button", { name: "Request deletion" });
    expect(confirm).toHaveAttribute(
      "data-reason",
      expect.stringContaining("changed while this was open"),
    );
    await user.click(confirm);
    expect(calledPaths()).not.toContain(DELETE);
    // Read again, on purpose: closing and reopening is the acknowledgement.
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await user.click(await ready("Delete"));
    await user.click(screen.getByRole("button", { name: "Request deletion" }));
    expect(calledPaths()).toContain(DELETE);
  });
});

describe("Snapshot now, when the policy's repositories change", () => {
  it("holds the confirm when the repository that was chosen is no longer one of them", async () => {
    mockApi({ [SNAPSHOT_NOW]: jsonResponse(receipt) });
    renderWithClient(
      <Live
        states={[
          ["Repository/media/nas", "Repository/media/offsite"],
          ["Repository/media/offsite", "ClusterRepository/shared"],
        ]}
      >
        {(repositories) => (
          <SnapshotNowDialog namespace="media" policy="nightly" repositories={repositories} />
        )}
      </Live>,
    );
    const user = userEvent.setup();
    await user.click(await ready("Snapshot now"));
    await user.click(screen.getByRole("radio", { name: /Prune it under/ }));
    await pickOption(user, "Repository", "nas");
    await user.click(screen.getByRole("button", { name: "poll" }));
    const confirm = screen.getByRole("button", { name: "Take the snapshot" });
    expect(confirm).toHaveAttribute(
      "data-reason",
      expect.stringContaining("nas is no longer a repository this policy writes into"),
    );
    await user.click(confirm);
    expect(calledPaths()).not.toContain(SNAPSHOT_NOW);
  });

  it("does not quietly widen to every repository when the list shrinks to one", async () => {
    mockApi({ [SNAPSHOT_NOW]: jsonResponse(receipt) });
    renderWithClient(
      <Live
        states={[
          ["Repository/media/nas", "Repository/media/offsite"],
          ["Repository/media/offsite"],
        ]}
      >
        {(repositories) => (
          <SnapshotNowDialog namespace="media" policy="nightly" repositories={repositories} />
        )}
      </Live>,
    );
    const user = userEvent.setup();
    await user.click(await ready("Snapshot now"));
    await user.click(screen.getByRole("radio", { name: /Prune it under/ }));
    await pickOption(user, "Repository", "nas");
    await user.click(screen.getByRole("button", { name: "poll" }));
    expect(screen.getByRole("button", { name: "Take the snapshot" })).toHaveAttribute(
      "aria-disabled",
      "true",
    );
  });
});
