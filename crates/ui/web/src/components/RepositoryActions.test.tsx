import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import {
  jsonResponse,
  meWith,
  mockApi,
  pickOption,
  renderWithClient,
  sentBody,
} from "../test-utils";
import { detail, receipt } from "./drawer/repository/RepositoryDrawer.test-utils";
import { RepositoryActions } from "./RepositoryActions";

/** Every `id` in the document, for the duplicate-id check. */
function ids(): string[] {
  return [...document.querySelectorAll("[id]")].map((el) => el.id);
}

describe("repository actions use SuspendToggle/RunDialog", () => {
  it("mounts twice with no duplicate ids, the maintenance mode picker included", async () => {
    mockApi({});
    renderWithClient(
      <>
        <div data-testid="one">
          <RepositoryActions detail={detail} />
        </div>
        <div data-testid="two">
          <RepositoryActions detail={detail} />
        </div>
      </>,
    );
    const user = userEvent.setup();
    const seen: string[] = [];
    for (const id of ["one", "two"]) {
      const scope = await screen.findByTestId(id);
      const run = within(scope).getByRole("button", { name: /Run maintenance/ });
      await waitFor(() => {
        expect(run).not.toHaveAttribute("aria-disabled");
      });
      await user.click(run);
      const dialog = await screen.findByRole("dialog", { name: "Run maintenance" });
      const picker = within(dialog).getByLabelText("Mode");
      seen.push(picker.id);
      await user.keyboard("{Escape}");
    }
    expect(seen[0]).not.toBe(seen[1]);
    const all = ids();
    expect(new Set(all).size).toBe(all.length);
  });

  it("renders a refused capability as refused, with the short reason kind", async () => {
    mockApi({ "/api/v1/me": meWith({}) });
    renderWithClient(<RepositoryActions detail={detail} />);
    const scan = await screen.findByRole("button", { name: /Scan catalog/ });
    await waitFor(() => {
      expect(scan).toHaveAttribute("aria-disabled", "true");
    });
    const reason = document.getElementById(scan.getAttribute("aria-describedby") ?? "");
    expect(reason).toHaveAttribute("data-kind-of-reason", "refused");
    expect(reason).toHaveTextContent("is not permitted");
  });

  it("words suspend from the CRD contract: spec.suspend, and restores held too", async () => {
    mockApi({});
    renderWithClient(<RepositoryActions detail={detail} />);
    const user = userEvent.setup();
    const suspend = await screen.findByRole("button", { name: "Suspend" });
    await waitFor(() => {
      expect(suspend).not.toHaveAttribute("aria-disabled");
    });
    await user.click(suspend);
    const confirm = screen.getByRole("dialog", { name: "Suspend" });
    expect(confirm).toHaveTextContent("spec.suspend");
    expect(confirm).toHaveTextContent("restores");
    expect(confirm).toHaveTextContent("Repository nas in media");
    expect(within(confirm).getByRole("button", { name: "Suspend nas" })).toBeInTheDocument();
  });

  it("asks for a maintenance run through RunDialog's mode picker", async () => {
    mockApi({});
    renderWithClient(<RepositoryActions detail={detail} />);
    const user = userEvent.setup();
    const run = await screen.findByRole("button", { name: /Run maintenance/ });
    await waitFor(() => {
      expect(run).not.toHaveAttribute("aria-disabled");
    });
    await user.click(run);
    const dialog = screen.getByRole("dialog", { name: "Run maintenance" });
    expect(dialog).toHaveTextContent("Repository/media/nas");
    await pickOption(user, "Mode", "full");
    expect(within(dialog).getByLabelText("Mode")).toHaveTextContent(/full/i);
  });
});

describe("repository actions never send an empty namespace", () => {
  // The handler answers 400 for `namespace: ""`; an unset namespace is omitted.
  const blank = { ...detail, summary: { ...detail.summary, namespace: "" } };

  async function confirm(trigger: RegExp, dialog: string, button: RegExp) {
    const user = userEvent.setup();
    const open = await screen.findByRole("button", { name: trigger });
    await waitFor(() => {
      expect(open).not.toHaveAttribute("aria-disabled");
    });
    await user.click(open);
    await user.click(
      within(screen.getByRole("dialog", { name: dialog })).getByRole("button", { name: button }),
    );
  }

  it("omits namespace from a catalog scan when the summary's is empty", async () => {
    const path = "/api/v1/actions/scan-catalog";
    mockApi({ [path]: jsonResponse({ ...receipt, note: null }) });
    renderWithClient(<RepositoryActions detail={blank} />);
    await confirm(/Scan catalog/, "Scan catalog", /Request a scan/);
    await waitFor(() => {
      expect(() => sentBody(path)).not.toThrow();
    });
    expect(sentBody(path)).toEqual({ kind: "repository", name: "nas" });
    expect(sentBody(path)).not.toHaveProperty("namespace");
  });

  it("omits namespace from a suspend when the summary's is empty", async () => {
    const path = "/api/v1/actions/suspend";
    mockApi({ [path]: jsonResponse(receipt) });
    renderWithClient(<RepositoryActions detail={blank} />);
    await confirm(/^Suspend$/, "Suspend", /^Suspend nas$/);
    await waitFor(() => {
      expect(() => sentBody(path)).not.toThrow();
    });
    expect(sentBody(path)).toEqual({ kind: "repository", name: "nas", suspend: true });
    expect(sentBody(path)).not.toHaveProperty("namespace");
  });
});
