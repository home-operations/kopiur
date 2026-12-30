import { describe, expect, it } from "vitest";

import type { DoctorObjectView } from "../api/types";
import { rollsUpObjects } from "./doctorRollup";

const object = (name: string, message: string): DoctorObjectView => ({
  kind: "snapshot",
  namespace: "media",
  name,
  failing: true,
  message,
});

describe("rollsUpObjects", () => {
  it("is true when the sentence is its one object's message with a lead-in", () => {
    expect(
      rollsUpObjects("1 blocked or stuck: snapshot media/a: blocked on X. Fix: do Y", [
        object("a", "blocked on X. Fix: do Y"),
      ]),
    ).toBe(true);
  });

  it("is true when every object's message is in it, reason prefix or not", () => {
    expect(
      rollsUpObjects("2 warning(s): Held media/a: held by a gate | Late media/b: late again", [
        object("a", "Held: held by a gate"),
        object("b", "late again"),
      ]),
    ).toBe(true);
  });

  it("is false for a capped sentence: an object it left out is not said twice", () => {
    expect(
      rollsUpObjects("3 blocked or stuck: snapshot media/a: stuck (+2 more)", [
        object("a", "stuck"),
        object("b", "blocked on something else entirely"),
      ]),
    ).toBe(false);
  });

  it("is false for a sentence of its own, and for a check about no object", () => {
    expect(
      rollsUpObjects("2 failed object(s) retained as history, none in the last 24h", [
        object("a", "source PVC does not exist"),
      ]),
    ).toBe(false);
    expect(rollsUpObjects("anything", [])).toBe(false);
  });
});
