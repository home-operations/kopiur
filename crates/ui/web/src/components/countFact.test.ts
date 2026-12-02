import { describe, expect, it } from "vitest";

import { countFact } from "./countFact";

describe("countFact", () => {
  it("maps an absent count to the typed not-applicable absence", () => {
    expect(countFact(null)).toEqual({ absent: "na" });
    expect(countFact(undefined)).toEqual({ absent: "na" });
  });

  it("renders zero and large counts through humanCount's en-US grouping", () => {
    expect(countFact(0)).toBe("0");
    expect(countFact(12345)).toBe("12,345");
  });
});
