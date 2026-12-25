import type { ReactElement } from "react";
import { screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import type { DoctorCheckView } from "../api/types";
import { bodyRows, nth, renderWithRouter } from "../test-utils";
import {
  credentialsNotPermitted,
  credentialsUnreadable,
  serverCheck,
} from "../testing/doctorFixture";
import { DoctorChecks } from "./DoctorChecks";

/** The table sorts through the address bar, so it renders inside a router. */
async function render(element: ReactElement) {
  renderWithRouter(element);
  await screen.findByRole("table");
}

/**
 * Rows as the server emits them (`../testing/doctorFixture`), plus one no
 * server of this vintage can send: a check, scope and outcome this bundle has
 * never heard of, which is the only way to exercise the unread arms.
 */
const checks: DoctorCheckView[] = [
  // Pass, installation-wide.
  serverCheck("crds-installed"),
  // Not permitted: the Secret read was refused and nothing vouches for it.
  credentialsNotPermitted,
  // Fail, with a listing it was refused beside the finding.
  serverCheck("no-stuck-work"),
  // Not permitted, installation-wide: the admission probe.
  serverCheck("webhook-admits"),
  {
    ...serverCheck("crds-installed"),
    check: "quantum-parity",
    title: "quantum parity",
    // `DoctorScopeView` and `DoctorOutcomeView` are closed enums with no
    // fallback variant, so a newer server is the only way these arrive — and
    // each must render as the unread word, never as a guess.
    scope: "galactic" as DoctorCheckView["scope"],
    outcome: "Skipped" as DoctorCheckView["outcome"],
  },
];

describe("DoctorChecks", () => {
  it("renders one row per check with its outcome lamp, and only a failure carries what/why/fix", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(<DoctorChecks checks={checks} namespace={undefined} />);
    const table = screen.getByRole("table", { name: "Doctor checks" });
    const rows = bodyRows(table);
    expect(rows).toHaveLength(5);

    const pass = nth(rows, 0);
    expect(pass.querySelector(".health")).toHaveAttribute("data-health", "healthy");
    expect(pass.querySelector(".health")).toHaveTextContent("Pass");
    expect(pass).toHaveTextContent("CRDs installed");
    expect(pass).toHaveTextContent("crds-installed");

    const fail = nth(rows, 2);
    expect(fail.querySelector(".health")).toHaveAttribute("data-health", "failed");
    expect(fail).toHaveTextContent("snapshot media/nightly-1: blocked on MoverPermitted=False");
    expect(fail).toHaveTextContent("this block never self-heals");
    const fix = fail.querySelector(".fix-plate");
    expect(fix).toHaveTextContent("Fix");
    expect(fix).toHaveTextContent("run the command in the condition message above");

    const unread = nth(rows, 4);
    expect(unread.querySelector(".health")).toHaveAttribute("data-health", "unknown");
    expect(unread.querySelector(".health")).toHaveTextContent("Skipped");
    warn.mockRestore();
  });

  it("renders a warning as its one sentence, with no fix plate to invent", async () => {
    await render(<DoctorChecks checks={[credentialsUnreadable]} namespace={undefined} />);
    const row = nth(bodyRows(screen.getByRole("table")), 0);
    expect(row.querySelector(".health")).toHaveAttribute("data-health", "degraded");
    expect(row).toHaveTextContent(
      "could not verify 1 secret(s): media/nas-pw: 500 InternalError: etcd timeout",
    );
    expect(row.querySelector(".fix-plate")).toBeNull();
    // A warning about the cluster is not a permission problem.
    expect(row).not.toHaveAttribute("data-not-permitted");
    expect(row.querySelector(".doctor-checks__denied")).toBeNull();
  });

  it("names each check as `id: title` on one line (#695)", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(<DoctorChecks checks={checks} namespace={undefined} />);
    const rows = bodyRows(screen.getByRole("table"));
    const cell = nth(rows, 2).querySelector(".doctor-checks__check");
    expect(cell).not.toBeNull();
    // One element, read in one breath: the id, a separator, the title.
    expect(cell?.textContent).toBe("no-stuck-work: no blocked or stuck work");
    expect(cell?.firstElementChild).toHaveClass("doctor-checks__id");
    warn.mockRestore();
  });

  it("never renders a finding on a passing check, even if text rode along", async () => {
    // A pass has nothing to say. #695: the console printed a long sentence
    // under a check the CLI reported `ok`; whatever a server sends with a
    // Pass, the row must not read as a finding.
    const chatty: DoctorCheckView[] = [
      { ...serverCheck("recent-warnings"), what: "131 failed object(s) retained as history" },
    ];
    await render(<DoctorChecks checks={chatty} namespace={undefined} />);
    const row = nth(bodyRows(screen.getByRole("table")), 0);
    expect(row).toHaveTextContent("recent-warnings: recent warning events");
    expect(row).not.toHaveTextContent("retained as history");
    expect(row.querySelector(".finding")).toBeNull();
  });

  it("says what the server says each check read, including the two that are both", async () => {
    // The scope is `DoctorCheckView.scope`, not a table kept here. The client
    // used to own that table and it was already wrong: `list_repos` lists
    // `Repository` inside the namespace and `ClusterRepository` cluster-wide,
    // so the repository checks were never purely namespace-scoped and
    // "scoped to media" over them was an overstatement.
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(<DoctorChecks checks={checks} namespace="media" />);
    const rows = bodyRows(screen.getByRole("table"));
    // Namespace-scoped: narrowed, and only narrowed.
    expect(nth(rows, 2)).toHaveTextContent("scoped to media");
    expect(nth(rows, 2)).not.toHaveTextContent(/cluster-scoped/i);
    // Mixed: narrowed for namespaced objects, and not for cluster-scoped ones.
    expect(nth(rows, 1)).toHaveTextContent("scoped to media");
    expect(nth(rows, 1)).toHaveTextContent(/cluster-scoped/i);
    // Installation-wide: says so, and that the namespace does not apply.
    expect(nth(rows, 0)).toHaveTextContent(/installation-wide/i);
    expect(nth(rows, 3)).toHaveTextContent(/installation-wide/i);
    // A scope this bundle cannot read renders the word, never a guess.
    expect(nth(rows, 4)).toHaveTextContent(/scope not known/i);
    expect(nth(rows, 4)).toHaveTextContent("galactic");
    warn.mockRestore();
  });

  it("does not claim a namespace narrowed anything when the run had none", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(<DoctorChecks checks={checks} namespace={undefined} />);
    const rows = bodyRows(screen.getByRole("table"));
    expect(nth(rows, 2)).toHaveTextContent(/every namespace/i);
    expect(nth(rows, 1)).toHaveTextContent(/every namespace/i);
    expect(nth(rows, 1)).toHaveTextContent(/cluster-scoped/i);
    expect(nth(rows, 0)).toHaveTextContent(/installation-wide/i);
    expect(nth(rows, 0)).not.toHaveTextContent(/does not apply/i);
    warn.mockRestore();
  });

  it("shows a check the viewer may not run with the server's sentence and fix (#798)", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(<DoctorChecks checks={checks} namespace={undefined} />);
    const rows = bodyRows(screen.getByRole("table"));

    const secrets = nth(rows, 1);
    expect(secrets).toHaveAttribute("data-not-permitted", "true");
    // Its own lamp: not a warning about the cluster.
    expect(secrets.querySelector(".health")).toHaveAttribute("data-health", "unknown");
    expect(secrets.querySelector(".health")).toHaveTextContent("Not permitted");
    const plate = secrets.querySelector(".doctor-checks__denied");
    expect(plate).toHaveTextContent("you may not get secrets in namespace media");
    // The server's backticks are drawn as code, not shown as characters.
    expect(plate?.querySelector(".fix-plate")).toHaveTextContent(
      "grant get on secrets in namespace media to run this check",
    );
    expect(
      [...(plate?.querySelectorAll(".fix-plate code") ?? [])].map((code) => code.textContent),
    ).toEqual(["get", "secrets"]);
    // What the issue reported: kube's `Status` struct in the row.
    expect(secrets).not.toHaveTextContent("Status {");

    const probe = nth(rows, 3);
    expect(probe).toHaveAttribute("data-not-permitted", "true");
    expect(probe).toHaveTextContent(
      "you may not create snapshotpolicies in namespace kopiur-system",
    );

    // A pass is not marked, and has no plate.
    expect(nth(rows, 0)).not.toHaveAttribute("data-not-permitted");
    expect(nth(rows, 0).querySelector(".doctor-checks__denied")).toBeNull();
    warn.mockRestore();
  });

  it("keeps a failure's verdict and adds what it was refused beneath it", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(<DoctorChecks checks={checks} namespace={undefined} />);
    const fail = nth(bodyRows(screen.getByRole("table")), 2);
    expect(fail.querySelector(".health")).toHaveAttribute("data-health", "failed");
    // The row is a failure, not a not-permitted row.
    expect(fail).not.toHaveAttribute("data-not-permitted");
    const plate = fail.querySelector(".doctor-checks__denied");
    expect(plate).toHaveTextContent("you may not list snapshotschedules");
    expect(plate?.querySelector(".fix-plate")).toHaveTextContent(
      "grant list on snapshotschedules to run this check",
    );
    warn.mockRestore();
  });

  it("shows a pass the controller vouched for as a pass, with its note and no fix", async () => {
    // `credentials-present` for a viewer who cannot read the Secret, on a
    // repository the controller connected to with it: the CLI prints `ok`
    // and so does the console — with the note, so nobody mistakes it for a
    // Secret this viewer read.
    const noted = serverCheck("credentials-present");
    await render(<DoctorChecks checks={[noted]} namespace={undefined} />);
    const row = nth(bodyRows(screen.getByRole("table")), 0);
    expect(row.querySelector(".health")).toHaveAttribute("data-health", "healthy");
    expect(row).not.toHaveAttribute("data-not-permitted");
    const note = row.querySelector(".doctor-checks__denied");
    expect(note).toHaveTextContent(
      "Secret media/nas-pw is not readable by you; the controller connected with it",
    );
    // The denial marks the note; it does not turn a pass into a finding.
    expect(note?.querySelector("svg")).not.toBeNull();
    expect(row.querySelector(".finding")).toBeNull();
    expect(row.querySelector(".fix-plate")).toBeNull();
  });
});
