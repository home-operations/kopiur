import { describe, expect, it } from "vitest";

import type { DoctorObjectView, DoctorOtherObjectView } from "../api/types";
import { rollsUpObjects } from "./doctorRollup";

const object = (name: string, message: string): DoctorObjectView => ({
  kind: "snapshot",
  namespace: "media",
  name,
  failing: true,
  message,
});

const other = (kind: string, name: string, message: string): DoctorOtherObjectView => ({
  kind,
  namespace: "media",
  name,
  failing: false,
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

  it("counts a finding on a kind this build does not know as listed", () => {
    expect(
      rollsUpObjects("2 warning(s): Held media/a: held by a gate | Odd media/t: beamed up", [
        object("a", "Held: held by a gate"),
        other("Teleport", "t", "Odd: beamed up"),
      ]),
    ).toBe(true);
  });

  it("is false while the sentence counts more than are listed under it", () => {
    // The sentence says two; one is listed. Whatever the other is, hiding
    // the sentence would hide it.
    expect(
      rollsUpObjects("2 warning(s): Held media/a: held by a gate | Odd media/t: beamed up", [
        object("a", "Held: held by a gate"),
      ]),
    ).toBe(false);
  });

  it("is false for a capped sentence: an object it left out is not said twice", () => {
    expect(
      rollsUpObjects("3 blocked or stuck: snapshot media/a: stuck (+2 more)", [
        object("a", "stuck"),
        object("b", "blocked on something else entirely"),
      ]),
    ).toBe(false);
  });

  it("is false while the sentence says more than its objects do", () => {
    // Every message is in it, and so is an explanation nothing below repeats.
    expect(
      rollsUpObjects(
        "1 failed object(s) retained as history: snapshot media/a: source PVC does not exist. They are kept on purpose so a past failure can still be diagnosed: each SnapshotSchedule keeps its newest failedJobsHistoryLimit failed Snapshots per repository and deletes older ones as newer failures arrive.",
        [object("a", "source PVC does not exist")],
      ),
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
