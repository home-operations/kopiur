import type { ReactElement } from "react";
import { screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import type { DoctorCheckView } from "../api/types";
import { nth, renderWithRouter } from "../test-utils";
import {
  credentialsNotPermitted,
  credentialsUnreadable,
  serverCheck,
} from "../testing/doctorFixture";
import { DoctorChecks } from "./DoctorChecks";

/** The report's references are links, so it renders inside a router. */
async function render(element: ReactElement) {
  renderWithRouter(element);
  await screen.findAllByRole("listitem");
}

/** One row per check, in the order the report draws them. */
function checkRows(): HTMLElement[] {
  return Array.from(document.querySelectorAll<HTMLElement>(".doctor-check"));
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

/** The row of one check, wherever the report's order put it. */
function rowOf(rows: readonly HTMLElement[], id: string): HTMLElement {
  const row = rows.find((r) => r.querySelector(".doctor-checks__id")?.textContent === id);
  if (row === undefined) throw new Error(`no row for ${id}`);
  return row;
}

describe("DoctorChecks", () => {
  it("renders one row per check with its outcome lamp, and only a failure carries what/why/fix", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(<DoctorChecks checks={checks} namespace={undefined} />);
    const rows = checkRows();
    expect(rows).toHaveLength(5);
    const named = (id: string) => {
      const row = rows.find((r) => r.dataset.check === id);
      if (row === undefined) throw new Error(`no row for ${id}`);
      return row;
    };

    const pass = named("crds-installed");
    expect(pass.querySelector(".health")).toHaveAttribute("data-health", "healthy");
    expect(pass.querySelector(".health")).toHaveTextContent("Pass");
    expect(pass).toHaveTextContent("CRDs installed");
    expect(pass).toHaveTextContent("crds-installed");

    const fail = named("no-stuck-work");
    expect(fail.querySelector(".health")).toHaveAttribute("data-health", "failed");
    // The check's sentence is its one object's message again ("1 blocked or
    // stuck: snapshot media/nightly-1: blocked on …"): it is said once, by
    // the object, and so is the fix they share.
    expect(fail.textContent.split("blocked on MoverPermitted=False")).toHaveLength(2);
    expect(fail).not.toHaveTextContent("1 blocked or stuck");
    expect(within(fail).getByRole("link", { name: /nightly-1$/ })).toBeInTheDocument();
    expect(fail).toHaveTextContent("this block never self-heals");
    const fixes = Array.from(fail.querySelectorAll(".doctor-checks__objects .fix-plate"));
    expect(fixes).toHaveLength(1);
    expect(nth(fixes, 0)).toHaveTextContent("Fix");
    expect(nth(fixes, 0)).toHaveTextContent("run the command in the condition message above");
    expect(fail.textContent.split("run the command in the condition message above")).toHaveLength(
      2,
    );

    const unread = named("quantum-parity");
    expect(unread.querySelector(".health")).toHaveAttribute("data-health", "unknown");
    expect(unread.querySelector(".health")).toHaveTextContent("Skipped");
    warn.mockRestore();
  });

  it("renders a warning as its one sentence, with no fix plate to invent", async () => {
    await render(<DoctorChecks checks={[credentialsUnreadable]} namespace={undefined} />);
    const row = nth(checkRows(), 0);
    expect(row.querySelector(".health")).toHaveAttribute("data-health", "degraded");
    expect(row).toHaveTextContent(
      "could not verify 1 secret(s): media/nas-pw: 500 InternalError: etcd timeout",
    );
    expect(row.querySelector(".fix-plate")).toBeNull();
    // A warning about the cluster is not a permission problem.
    expect(row).not.toHaveAttribute("data-not-permitted");
    expect(row.querySelector(".doctor-checks__denied")).toBeNull();
  });

  it("names each check by its title, with its id beside it as the token to copy (#695)", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(<DoctorChecks checks={checks} namespace={undefined} />);
    const rows = checkRows();
    const row = rowOf(rows, "no-stuck-work");
    // The title is what the row is called; the id is the muted mono token
    // `?checks=` and the CLI take — never a second, unexplained finding.
    expect(row.querySelector(".doctor-checks__check")?.textContent).toBe(
      "no blocked or stuck work",
    );
    expect(row.querySelector(".doctor-checks__id")).toHaveClass("mono");
    expect(row.querySelector(".doctor-checks__finding .doctor-checks__id")).toBeNull();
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
    const row = nth(checkRows(), 0);
    expect(row).toHaveTextContent("recent warning events");
    expect(row).toHaveClass("doctor-check--pass");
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
    const rows = checkRows();
    // Namespace-scoped: narrowed, and only narrowed.
    expect(rowOf(rows, "no-stuck-work")).toHaveTextContent("scoped to media");
    expect(rowOf(rows, "no-stuck-work")).not.toHaveTextContent(/cluster-scoped/i);
    // Mixed: narrowed for namespaced objects, and not for cluster-scoped ones.
    expect(rowOf(rows, "credentials-present")).toHaveTextContent("scoped to media");
    expect(rowOf(rows, "credentials-present")).toHaveTextContent(/cluster-scoped/i);
    // Installation-wide: says so, and that the namespace does not apply.
    expect(rowOf(rows, "crds-installed")).toHaveTextContent(/installation-wide/i);
    expect(rowOf(rows, "webhook-admits")).toHaveTextContent(/installation-wide/i);
    // A scope this bundle cannot read renders the word, never a guess.
    expect(rowOf(rows, "quantum-parity")).toHaveTextContent(/scope not known/i);
    expect(rowOf(rows, "quantum-parity")).toHaveTextContent("galactic");
    warn.mockRestore();
  });

  it("does not claim a namespace narrowed anything when the run had none", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(<DoctorChecks checks={checks} namespace={undefined} />);
    const rows = checkRows();
    expect(rowOf(rows, "no-stuck-work")).toHaveTextContent(/every namespace/i);
    expect(rowOf(rows, "credentials-present")).toHaveTextContent(/every namespace/i);
    expect(rowOf(rows, "credentials-present")).toHaveTextContent(/cluster-scoped/i);
    expect(rowOf(rows, "crds-installed")).toHaveTextContent(/installation-wide/i);
    expect(rowOf(rows, "crds-installed")).not.toHaveTextContent(/does not apply/i);
    warn.mockRestore();
  });

  it("shows a check the viewer may not run with the server's sentence and fix (#798)", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(<DoctorChecks checks={checks} namespace={undefined} />);
    const rows = checkRows();

    const secrets = rowOf(rows, "credentials-present");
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

    const probe = rowOf(rows, "webhook-admits");
    expect(probe).toHaveAttribute("data-not-permitted", "true");
    expect(probe).toHaveTextContent(
      "you may not create snapshotpolicies in namespace kopiur-system",
    );

    // A pass is not marked, and has no plate.
    expect(rowOf(rows, "crds-installed")).not.toHaveAttribute("data-not-permitted");
    expect(rowOf(rows, "crds-installed").querySelector(".doctor-checks__denied")).toBeNull();
    warn.mockRestore();
  });

  it("keeps a failure's verdict and adds what it was refused beneath it", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(<DoctorChecks checks={checks} namespace={undefined} />);
    const fail = rowOf(checkRows(), "no-stuck-work");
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
    const row = nth(checkRows(), 0);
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

describe("DoctorChecks — order", () => {
  it("shows failures, then warnings, then what could not run, before the passes", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(
      <DoctorChecks
        checks={[
          serverCheck("crds-installed"),
          serverCheck("controller-running"),
          credentialsUnreadable,
          credentialsNotPermitted,
          serverCheck("no-stuck-work"),
        ]}
        namespace={undefined}
      />,
    );
    const outcomes = checkRows().map((row) =>
      row.querySelector(".health")?.getAttribute("data-health"),
    );
    expect(outcomes).toEqual(["failed", "degraded", "unknown", "healthy", "healthy"]);
    // The server's order is kept within an outcome.
    const passes = checkRows().slice(3);
    expect(nth(passes, 0)).toHaveTextContent("crds-installed");
    expect(nth(passes, 1)).toHaveTextContent("controller-running");
    warn.mockRestore();
  });
});

describe("DoctorChecks — the objects a check found", () => {
  const found: DoctorCheckView = {
    ...serverCheck("no-stuck-work"),
    what: "3 blocked or stuck: snapshot media/a: …; snapshot media/b: … (+1 more)",
    objects: [
      {
        kind: "snapshot",
        namespace: "media",
        name: "a",
        failing: true,
        message: "blocked on MoverPermitted=False. Fix: annotate the namespace",
        at: "2026-10-08T11:00:00Z",
      },
      { kind: "snapshot", namespace: "media", name: "b", failing: true, message: "stuck" },
      {
        kind: "clusterRepository",
        name: "shared",
        failing: false,
        message: "held on purpose",
        fix: "nothing to do",
      },
    ],
  };

  it("lists every one under the capped sentence, each a link with its own words", async () => {
    await render(
      <DoctorChecks
        checks={[found]}
        namespace={undefined}
        now={new Date("2026-10-08T12:00:00Z")}
      />,
    );
    const row = nth(checkRows(), 0);
    expect(row).toHaveTextContent("(+1 more)");
    const list = within(row).getByRole("list", { name: "Objects no-stuck-work found" });
    const items = within(list).getAllByRole("listitem");
    expect(items).toHaveLength(3);
    expect(within(nth(items, 0)).getByRole("link", { name: /a$/ }).getAttribute("href")).toMatch(
      /inspect=snapshot%2Fmedia%2Fa$/,
    );
    expect(nth(items, 0)).toHaveTextContent("blocked on MoverPermitted=False.");
    expect(nth(items, 0).querySelector(".fix-plate")).toHaveTextContent("annotate the namespace");
    expect(nth(items, 0)).toHaveTextContent("1h ago");
    expect(nth(items, 1)).toHaveTextContent("stuck");
    // Reported, but not part of why the check is red.
    expect(nth(items, 2)).toHaveAttribute("data-failing", "false");
    expect(nth(items, 2)).toHaveTextContent("not counted as failing");
    expect(
      within(nth(items, 2))
        .getByRole("link", { name: /shared/ })
        .getAttribute("href"),
    ).toMatch(/inspect=cluster-repository%2Fshared$/);
  });

  it("says a roll-up of its objects once, through the objects, however many there are", async () => {
    const rolled: DoctorCheckView = {
      ...serverCheck("no-stuck-work"),
      check: "recent-warnings",
      what: "2 warning(s) in the last hour: MissingDependency media/a: missing dependency: Repository media/gone. | Held media/b: held by a gate",
      why: "warnings are how the operator says something needs a look",
      fix: "read each object's message",
      denied: [],
      objects: [
        {
          kind: "snapshotPolicy",
          namespace: "media",
          name: "a",
          failing: false,
          // An event's message leads with its reason; the sentence puts the
          // object's name between the two.
          message: "MissingDependency: missing dependency: Repository media/gone.",
        },
        {
          kind: "snapshot",
          namespace: "media",
          name: "b",
          failing: false,
          message: "held by a gate",
          fix: "release the gate",
        },
      ],
    };
    await render(<DoctorChecks checks={[rolled]} namespace={undefined} />);
    const row = nth(checkRows(), 0);
    expect(row).not.toHaveTextContent("2 warning(s) in the last hour");
    expect(row.querySelector(".finding")).toBeNull();
    expect(row.textContent.split("missing dependency: Repository media/gone.")).toHaveLength(2);
    // Why it matters is the check's own and is kept; its fix is drawn because
    // one object has none of its own to follow.
    expect(row).toHaveTextContent("warnings are how the operator says");
    expect(row.querySelector(".doctor-checks__finding > .fix-plate")).toHaveTextContent(
      "read each object's message",
    );
  });

  it("lists a finding on a kind this build does not know, by name and without a link", async () => {
    const check: DoctorCheckView = {
      ...serverCheck("no-stuck-work"),
      check: "recent-warnings",
      outcome: "Warn",
      what: "2 warning(s): Held media/a: held by a gate | Odd media/t: beamed up. Fix: beam down",
      why: null,
      fix: null,
      denied: [],
      objects: [
        {
          kind: "snapshot",
          namespace: "media",
          name: "a",
          failing: false,
          message: "Held: held by a gate",
        },
      ],
      otherObjects: [
        {
          kind: "Teleport",
          namespace: "media",
          name: "t",
          failing: false,
          message: "Odd: beamed up. Fix: beam down",
          at: "2026-10-08T11:00:00Z",
        },
      ],
    };
    await render(
      <DoctorChecks
        checks={[check]}
        namespace={undefined}
        now={new Date("2026-10-08T12:00:00Z")}
      />,
    );
    const row = nth(checkRows(), 0);
    const items = within(
      within(row).getByRole("list", { name: "Objects recent-warnings found" }),
    ).getAllByRole("listitem");
    expect(items).toHaveLength(2);
    const unknown = nth(items, 1);
    // Named as the cluster names it; there is no drawer to open for it.
    expect(unknown).toHaveTextContent("Teleport");
    expect(unknown).toHaveTextContent("media/t");
    expect(within(unknown).queryByRole("link")).toBeNull();
    expect(unknown).toHaveTextContent("1h ago");
    expect(unknown).toHaveTextContent("Odd: beamed up.");
    expect(unknown.querySelector(".fix-plate")).toHaveTextContent("beam down");
    // Both findings are under it, so the sentence that repeats them is not drawn.
    expect(row).not.toHaveTextContent("2 warning(s)");
  });

  it("keeps the check's sentence while it counts a finding that is not listed under it", async () => {
    // A server that did not send the unknown-kind finding: the sentence is
    // then the only place it is said, and it must stay.
    const check: DoctorCheckView = {
      ...serverCheck("no-stuck-work"),
      check: "recent-warnings",
      outcome: "Warn",
      what: "2 warning(s): Held media/a: held by a gate | Odd media/t: beamed up",
      why: null,
      fix: null,
      denied: [],
      objects: [
        {
          kind: "snapshot",
          namespace: "media",
          name: "a",
          failing: false,
          message: "Held: held by a gate",
        },
      ],
      otherObjects: [],
    };
    await render(<DoctorChecks checks={[check]} namespace={undefined} />);
    expect(nth(checkRows(), 0)).toHaveTextContent("Odd media/t: beamed up");
  });

  it("lists the same object twice without a duplicate React key", async () => {
    const errors = vi.spyOn(console, "error").mockImplementation(() => undefined);
    const twice = { kind: "snapshot" as const, namespace: "media", name: "a", failing: false };
    await render(
      <DoctorChecks
        checks={[
          {
            ...serverCheck("no-stuck-work"),
            outcome: "Warn",
            what: "2 warning(s) and a good deal more to say about them than either says",
            denied: [],
            objects: [
              { ...twice, message: "first warning" },
              { ...twice, message: "second warning" },
            ],
            otherObjects: [],
          },
        ]}
        namespace={undefined}
      />,
    );
    expect(screen.getByText("second warning")).toBeInTheDocument();
    expect(errors.mock.calls.filter(([m]) => String(m).includes("same key"))).toEqual([]);
    errors.mockRestore();
  });

  it("reads a report from a server that predates otherObjects without failing", async () => {
    // The console and its backend ship together, but a rolling upgrade can
    // put this bundle in front of an older one for a moment.
    const older = { ...serverCheck("no-stuck-work") } as Partial<DoctorCheckView>;
    delete older.otherObjects;
    await render(<DoctorChecks checks={[older as DoctorCheckView]} namespace={undefined} />);
    expect(
      within(nth(checkRows(), 0)).getByRole("list", { name: "Objects no-stuck-work found" }),
    ).toBeInTheDocument();
  });

  it("draws no list for a check about no object", async () => {
    await render(
      <DoctorChecks checks={[{ ...credentialsUnreadable, objects: [] }]} namespace={undefined} />,
    );
    expect(screen.queryByRole("list", { name: /^Objects / })).toBeNull();
  });
});
