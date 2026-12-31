import { describe, expect, it } from "vitest";

import { resolveName, resolveRef } from "./restorePick";

const opt = (value: string) => ({ value, label: value });

describe("resolveRef — what typed text and Enter choose", () => {
  it("never takes a partial match: db-1 is not db-10", () => {
    expect(resolveRef("db-1", [opt("media/db-10")])).toEqual({ take: "db-1" });
    expect(resolveRef("db", [opt("media/db-10")])).toEqual({ take: "db" });
  });

  it("takes the one listed object with exactly that name, with its namespace", () => {
    const only = opt("media/db-1");
    expect(resolveRef("db-1", [only, opt("media/db-10")])).toEqual({
      take: "media/db-1",
      option: only,
    });
  });

  it("refuses a name that is in several namespaces, and asks which", () => {
    const answer = resolveRef("db-1", [opt("media/db-1"), opt("billing/db-1")]);
    expect(answer).toEqual({
      refuse:
        "db-1 is listed more than once (media/db-1, billing/db-1). Pick one, or type it in full.",
    });
  });

  it("takes a fully typed reference as it is, listed or not", () => {
    const listed = opt("billing/db-1");
    expect(resolveRef("billing/db-1", [opt("media/db-1"), listed])).toEqual({
      take: "billing/db-1",
      option: listed,
    });
    expect(resolveRef("prod/db-1", [opt("media/db-1")])).toEqual({ take: "prod/db-1" });
  });

  it("reads a repository key the same way, by its last part", () => {
    const options = [opt("Repository/media/nas"), opt("ClusterRepository/nas")];
    const ambiguous = resolveRef("nas", options);
    expect(ambiguous !== undefined && "refuse" in ambiguous).toBe(true);
    expect(resolveRef("ClusterRepository/nas", options)).toEqual({
      take: "ClusterRepository/nas",
      option: options[1],
    });
  });

  it("chooses nothing for nothing", () => {
    expect(resolveRef("  ", [opt("media/db-1")])).toBeUndefined();
  });
});

describe("resolveName — a namespace typed and taken", () => {
  it("takes exactly what was typed, never the only partial match", () => {
    const prodEu = opt("prod-eu");
    expect(resolveName("prod", [prodEu])).toEqual({ take: "prod" });
    expect(resolveName("prod-eu", [prodEu])).toEqual({ take: "prod-eu", option: prodEu });
  });
});
