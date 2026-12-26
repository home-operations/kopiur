import { cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import { fetchMock, jsonResponse, ME, mockApi, mountApp, notifications } from "../../../test-utils";
import {
  detail,
  foot,
  meWithout,
  OPEN,
  PATH,
  row,
  snapshotNowBody,
} from "./SnapshotDrawer.test-utils";

describe("Snapshot drawer", () => {
  it("names the deletion policy in the delete confirmation and words it as a request", async () => {
    mockApi({ [PATH]: jsonResponse(detail()) });
    mountApp(OPEN);
    const user = userEvent.setup();
    const bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: /^Delete/ }));
    const confirm = within(bar).getByRole("dialog", { name: "Delete" });
    expect(confirm).toHaveTextContent("Delete");
    expect(confirm).toHaveTextContent(/deleted from the repository/);
    expect(confirm).toHaveTextContent(/cannot be restored from afterwards/);
    // 202: requested, not performed.
    expect(confirm).toHaveTextContent(/requested/);
    // The one button that commits a destruction is the one drawn as danger.
    expect(within(bar).getByRole("button", { name: "Request deletion" })).toHaveClass(
      "button--danger",
    );
  });

  it("manages focus on the delete confirmation, and Escape closes only it", async () => {
    mockApi({ [PATH]: jsonResponse(detail()) });
    mountApp(OPEN);
    const user = userEvent.setup();
    const bar = await foot();
    const trigger = await within(bar).findByRole("button", { name: /^Delete/ });
    await user.click(trigger);
    // Focus moves into the question, which floats above the bar.
    expect(within(bar).getByRole("dialog", { name: "Delete" })).toContainElement(
      document.activeElement as HTMLElement,
    );

    await user.keyboard("{Escape}");
    expect(within(bar).queryByRole("dialog", { name: "Delete" })).not.toBeInTheDocument();
    expect(trigger).toHaveFocus();
    expect(screen.getByRole("dialog")).toBeInTheDocument();
  });

  it("gives focus back after the deletion is requested", async () => {
    // The GET and the DELETE share a pathname, so the handler switches on method.
    fetchMock.resetMocks();
    fetchMock.mockResponse((request) => {
      const url = new URL(request.url, "http://localhost");
      if (url.pathname === "/api/v1/me") {
        return Promise.resolve(jsonResponse(ME));
      }
      if (url.pathname === PATH && request.method === "DELETE") {
        return Promise.resolve(
          jsonResponse({ kind: "deleteSnapshot", created: [], requestedAt: null, note: null }, 202),
        );
      }
      if (url.pathname === PATH) return Promise.resolve(jsonResponse(detail()));
      return Promise.resolve(new Response(null, { status: 404 }));
    });
    mountApp(OPEN);
    const user = userEvent.setup();
    const bar = await foot();
    const trigger = await within(bar).findByRole("button", { name: /^Delete/ });
    await user.click(trigger);
    await user.click(within(bar).getByRole("button", { name: "Request deletion" }));
    await waitFor(() => {
      expect(within(bar).queryByRole("dialog", { name: "Delete" })).not.toBeInTheDocument();
    });
    expect(trigger).toHaveFocus();
  });

  it("refuses to guess the consequence when the CR sets no deletion policy", async () => {
    mockApi({ [PATH]: jsonResponse(detail({ row: row({ deletionPolicy: null }) })) });
    mountApp(OPEN);
    const user = userEvent.setup();
    const bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: /^Delete/ }));
    const confirm = within(bar).getByRole("dialog", { name: "Delete" });
    expect(confirm).toHaveTextContent("not set (the operator decides)");
    expect(confirm).toHaveTextContent(/cannot tell which applies/);
    expect(confirm.querySelector('[data-consequence="unknown"]')).not.toBeNull();
  });

  it("renders the delete receipt's note, where a breaker hold explains itself", async () => {
    fetchMock.resetMocks();
    fetchMock.mockResponse((request) => {
      const url = new URL(request.url, "http://localhost");
      if (url.pathname === "/api/v1/me") {
        return Promise.resolve(jsonResponse(ME));
      }
      if (url.pathname === PATH && request.method === "DELETE") {
        return Promise.resolve(
          jsonResponse(
            {
              kind: "deleteSnapshot",
              created: [],
              requestedAt: "2026-09-10T09:00:00Z",
              note: "Held by the repository's mass-deletion breaker: 14 external deletes exceed the threshold of 10.",
            },
            202,
          ),
        );
      }
      if (url.pathname === PATH) return Promise.resolve(jsonResponse(detail()));
      return Promise.resolve(new Response(null, { status: 404 }));
    });
    mountApp(OPEN);
    const user = userEvent.setup();
    const bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: /^Delete/ }));
    await user.click(within(bar).getByRole("button", { name: "Request deletion" }));
    const toasts = await notifications();
    // Inside the open drawer's dialog: outside it the page is inert.
    expect(toasts.closest("dialog")).not.toBeNull();
    expect(await within(toasts).findByText(/mass-deletion breaker/)).toBeInTheDocument();
    // "requested", never "deleted".
    expect(
      within(toasts).getByText(/Delete snapshot media\/nightly-29 requested/),
    ).toBeInTheDocument();
  });

  it("asks for the pin explicitly and says that it is permanent", async () => {
    mockApi({ [PATH]: jsonResponse(detail()) });
    mountApp(OPEN);
    const user = userEvent.setup();
    const bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: /Snapshot now/ }));
    const pin = within(bar).getByRole("radio", { name: /Pin it/ });
    const prune = within(bar).getByRole("radio", { name: /Prune it/ });
    expect(pin).not.toBeChecked();
    expect(prune).not.toBeChecked();
    const confirm = within(bar).getByRole("button", { name: "Take the snapshot" });
    expect(confirm).toHaveAttribute("aria-disabled", "true");
    expect(confirm).toHaveAccessibleDescription(/Pinning is permanent, so choose it explicitly/);
    // Unanswered is "blocked", not "refused": the reader may, but has not chosen.
    const reasonId = confirm.getAttribute("aria-describedby") ?? "";
    expect(document.getElementById(reasonId)).toHaveAttribute("data-kind-of-reason", "blocked");
    const question = within(bar).getByRole("dialog", { name: "Snapshot now" });
    expect(question).toHaveTextContent(/permanently exempt from GFS pruning/);
    expect(question).toHaveTextContent("spec.pin: true");
    // Pinning keeps data; it is not styled as the destructive answer.
    expect(question.querySelector("[data-danger]")).toBeNull();
    await user.click(prune);
    expect(confirm).not.toHaveAttribute("aria-disabled");
  });

  it("sends the pin the reader actually chose, with the policy's namespace", async () => {
    mockApi({
      [PATH]: jsonResponse(detail()),
      "/api/v1/actions/snapshot-now": jsonResponse(
        { kind: "snapshotNow", created: [], requestedAt: null, note: null },
        201,
      ),
    });
    mountApp(OPEN);
    const user = userEvent.setup();
    const bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: /Snapshot now/ }));
    await user.click(within(bar).getByRole("radio", { name: /Pin it/ }));
    await user.click(within(bar).getByRole("button", { name: "Take the snapshot" }));
    await waitFor(() => {
      expect(snapshotNowBody()).not.toBeUndefined();
    });
    expect(snapshotNowBody()).toEqual({
      namespace: "media",
      policy: "nightly",
      tags: [],
      pin: true,
    });
    // A row carries no repositories, so the full fan-out runs: no restriction.
    expect(snapshotNowBody()).not.toHaveProperty("repository");
  });

  it("keeps a forbidden action visible, disabled and explained", async () => {
    mockApi({
      [PATH]: jsonResponse(detail()),
      "/api/v1/me": jsonResponse(meWithout("deleteSnapshots")),
    });
    mountApp(OPEN);
    const del = await within(await foot()).findByRole("button", { name: /^Delete/ });
    expect(del).toHaveAttribute("aria-disabled", "true");
    await waitFor(() => {
      expect(del).toHaveAttribute("data-reason", expect.stringContaining("is not permitted"));
    });
    expect(del.getAttribute("data-reason")).toContain("Delete snapshots");
  });

  it("refuses snapshot-now for a snapshot that names no policy, and says why", async () => {
    mockApi({ [PATH]: jsonResponse(detail({ row: row({ policy: null }) })) });
    mountApp(OPEN);
    const button = await within(await foot()).findByRole("button", { name: /Snapshot now/ });
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(button).toHaveAttribute(
      "data-reason",
      expect.stringContaining("names no SnapshotPolicy"),
    );
  });

  it("snapshot delete confirmation says an absent breaker note is not evidence", async () => {
    mockApi({ [PATH]: jsonResponse(detail()) });
    mountApp(OPEN);
    const user = userEvent.setup();
    const bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: /^Delete/ }));
    const confirm = within(bar).getByRole("dialog", { name: "Delete" });
    expect(confirm).toHaveTextContent("check the snapshot's conditions");
    expect(confirm).not.toHaveTextContent("the answer says so");
  });

  it("snapshot delete confirmation warns a pin does not stop deletion", async () => {
    const pinSentence = "A pin stops pruning, not this deletion.";
    mockApi({ [PATH]: jsonResponse(detail({ row: row({ pinned: true }) })) });
    mountApp(OPEN);
    const user = userEvent.setup();
    let bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: /^Delete/ }));
    expect(within(bar).getByRole("dialog", { name: "Delete" })).toHaveTextContent(pinSentence);
    cleanup();

    mockApi({ [PATH]: jsonResponse(detail({ row: row({ pinned: false }) })) });
    mountApp(OPEN);
    bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: /^Delete/ }));
    expect(within(bar).getByRole("dialog", { name: "Delete" })).not.toHaveTextContent(pinSentence);
  });

  it("snapshot delete confirm is danger variant", async () => {
    mockApi({ [PATH]: jsonResponse(detail()) });
    mountApp(OPEN);
    const user = userEvent.setup();
    const bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: /^Delete/ }));
    expect(within(bar).getByRole("button", { name: "Request deletion" })).toHaveClass(
      "button--danger",
    );
  });
});
