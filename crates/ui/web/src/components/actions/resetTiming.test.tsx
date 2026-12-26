import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import { useStatus } from "../../api/hooks";
import type { ActionReceipt } from "../../api/types";
import { ME, fetchMock, jsonResponse, renderWithClient } from "../../test-utils";
import { RestoreDialog } from "./RestoreDialog";
import { SnapshotNowDialog } from "./SnapshotNowDialog";

const receipt: ActionReceipt = { kind: "X", created: [], requestedAt: null, note: null };

/** A response the test releases by hand. */
function held() {
  let release: (response: Response) => void = () => undefined;
  const promise = new Promise<Response>((resolve) => {
    release = resolve;
  });
  return { promise, release };
}

/**
 * `/status` answers at once the first time and hangs afterwards — the refetch
 * every action triggers, on a slow apiserver. `action` answers as the test says.
 */
function mock(action: () => Promise<Response>) {
  let statusReads = 0;
  fetchMock.resetMocks();
  fetchMock.mockResponse((request) => {
    const { pathname } = new URL(request.url, "http://localhost");
    if (pathname === "/api/v1/me") return Promise.resolve(jsonResponse(ME));
    if (pathname === "/api/v1/status") {
      statusReads += 1;
      return statusReads === 1
        ? Promise.resolve(jsonResponse({ report: {}, now: "2026-10-08T02:00:00Z" }))
        : new Promise<Response>(() => undefined);
    }
    if (pathname.startsWith("/api/v1/actions/")) return action();
    return Promise.resolve(jsonResponse([]));
  });
}

/** A read the action invalidates, so its refetch is what `onSettled` waits on. */
function Status() {
  useStatus("media");
  return null;
}

async function ready(name: string) {
  const trigger = await screen.findByRole("button", { name });
  await waitFor(() => {
    expect(trigger).not.toHaveAttribute("aria-disabled");
  });
  return trigger;
}

describe("Snapshot now — when its answers are forgotten", () => {
  it("forgets them the moment the snapshot is accepted, not when the refetches finish", async () => {
    mock(() => Promise.resolve(jsonResponse(receipt)));
    renderWithClient(
      <>
        <Status />
        <SnapshotNowDialog namespace="media" policy="nightly" />
      </>,
    );
    const user = userEvent.setup();
    await user.click(await ready("Snapshot now"));
    await user.click(screen.getByRole("radio", { name: /Pin it/ }));
    await user.click(screen.getByRole("button", { name: "Take the snapshot" }));
    // The receipt is in; `/status` is still being re-read, and stays that way.
    await screen.findByRole("status");
    await user.click(screen.getByRole("button", { name: "Snapshot now" }));
    expect(screen.getByRole("radio", { name: /Pin it/ })).not.toBeChecked();
  });

  it("leaves alone what was typed after sending: that is the next snapshot, not this one", async () => {
    const post = held();
    mock(() => post.promise);
    renderWithClient(<SnapshotNowDialog namespace="media" policy="nightly" />);
    const user = userEvent.setup();
    await user.click(await ready("Snapshot now"));
    await user.click(screen.getByRole("radio", { name: /Pin it/ }));
    await user.click(screen.getByRole("button", { name: "Take the snapshot" }));
    // Still in flight. Reopen and start on another one.
    await user.click(screen.getByRole("button", { name: "Snapshot now" }));
    await user.click(screen.getByRole("radio", { name: /Prune it under/ }));
    await user.type(screen.getByLabelText("Name (optional)"), "second");
    await act(async () => {
      post.release(jsonResponse(receipt));
      await new Promise((resolve) => setTimeout(resolve, 30));
    });
    expect(screen.getByLabelText("Name (optional)")).toHaveValue("second");
    expect(screen.getByRole("radio", { name: /Prune it under/ })).toBeChecked();
  });
});

describe("Restore — when its answers are forgotten", () => {
  async function fill(user: ReturnType<typeof userEvent.setup>) {
    await user.click(await ready("Restore"));
    await user.type(screen.getByLabelText("Snapshot name"), "nightly-1");
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(screen.getByRole("radio", { name: /Overwrite them/ }));
    await user.click(screen.getByRole("button", { name: "Create the restore" }));
  }

  it("forgets overwrite the moment the restore is accepted, not when the refetches finish", async () => {
    mock(() => Promise.resolve(jsonResponse(receipt)));
    renderWithClient(
      <>
        <Status />
        <RestoreDialog namespace="media" />
      </>,
    );
    const user = userEvent.setup();
    await fill(user);
    await screen.findByRole("status");
    await user.click(screen.getByRole("button", { name: "Restore" }));
    expect(screen.getByRole("radio", { name: /Overwrite them/ })).not.toBeChecked();
    expect(screen.getByLabelText("Claim name")).toHaveValue("");
  });

  it("leaves alone what was typed after sending", async () => {
    const post = held();
    mock(() => post.promise);
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = userEvent.setup();
    await fill(user);
    await user.click(screen.getByRole("button", { name: "Restore" }));
    await user.clear(screen.getByLabelText("Claim name"));
    await user.type(screen.getByLabelText("Claim name"), "other-claim");
    await act(async () => {
      post.release(jsonResponse(receipt));
      await new Promise((resolve) => setTimeout(resolve, 30));
    });
    expect(screen.getByLabelText("Claim name")).toHaveValue("other-claim");
  });

  it("still forgets overwrite when only another field was changed after sending", async () => {
    const post = held();
    mock(() => post.promise);
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = userEvent.setup();
    await fill(user);
    await user.click(screen.getByRole("button", { name: "Restore" }));
    await user.clear(screen.getByLabelText("Claim name"));
    await user.type(screen.getByLabelText("Claim name"), "other-claim");
    await act(async () => {
      post.release(jsonResponse(receipt));
      await new Promise((resolve) => setTimeout(resolve, 30));
    });
    // The new claim name stays; the last restore's "yes" does not ride along.
    expect(screen.getByLabelText("Claim name")).toHaveValue("other-claim");
    expect(screen.getByRole("radio", { name: /Overwrite them/ })).not.toBeChecked();
    expect(screen.getByRole("radio", { name: /Leave existing files alone/ })).not.toBeChecked();
    expect(screen.getByRole("button", { name: "Create the restore" })).toHaveAttribute(
      "aria-disabled",
      "true",
    );
  });

  it("keeps overwrite when that very question was answered again after sending", async () => {
    const post = held();
    mock(() => post.promise);
    renderWithClient(<RestoreDialog namespace="media" />);
    const user = userEvent.setup();
    await fill(user);
    await user.click(screen.getByRole("button", { name: "Restore" }));
    await user.click(screen.getByRole("radio", { name: /Leave existing files alone/ }));
    await act(async () => {
      post.release(jsonResponse(receipt));
      await new Promise((resolve) => setTimeout(resolve, 30));
    });
    expect(screen.getByRole("radio", { name: /Leave existing files alone/ })).toBeChecked();
    expect(screen.getByLabelText("Claim name")).toHaveValue("data");
  });
});

describe("Snapshot now — the pin answer after an edit in flight", () => {
  it("still forgets pin when only the name was changed after sending", async () => {
    const post = held();
    mock(() => post.promise);
    renderWithClient(<SnapshotNowDialog namespace="media" policy="nightly" />);
    const user = userEvent.setup();
    await user.click(await ready("Snapshot now"));
    await user.click(screen.getByRole("radio", { name: /Pin it/ }));
    await user.click(screen.getByRole("button", { name: "Take the snapshot" }));
    await user.click(screen.getByRole("button", { name: "Snapshot now" }));
    await user.type(screen.getByLabelText("Name (optional)"), "second");
    await act(async () => {
      post.release(jsonResponse(receipt));
      await new Promise((resolve) => setTimeout(resolve, 30));
    });
    expect(screen.getByLabelText("Name (optional)")).toHaveValue("second");
    expect(screen.getByRole("radio", { name: /Pin it/ })).not.toBeChecked();
    expect(screen.getByRole("button", { name: "Take the snapshot" })).toHaveAttribute(
      "data-reason",
      expect.stringContaining("Pinning is permanent"),
    );
  });
});
