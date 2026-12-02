/**
 * An identity cell's name (`ObjectCell`) wears `.mono` for the font family,
 * but must keep the table cell's `--text-sm` size: `.mono`'s `0.92em` shrank
 * every ledger's primary identifier to 11.96px, barely above the 11px kind
 * label and namespace beside it. jsdom computes no styles, so the stylesheet
 * is the only place this can be checked.
 */
import { describe, expect, it } from "vitest";

import { cssRules, readStyles, stripComments } from "./testing/css";

describe("identity cell name", () => {
  it("sets --text-sm on the name, which outranks .mono (one class) so it is not shrunk to 0.92em", () => {
    const rules = cssRules(stripComments(readStyles()));
    const mono = rules.find((r) => r.selector.split(",").some((s) => s.trim() === ".mono"));
    const name = rules.find((r) => r.selector.trim() === ".table__identity .row-link");
    expect(mono, ".mono rule exists").toBeDefined();
    expect(name, ".table__identity .row-link rule exists").toBeDefined();
    expect(name?.body).toMatch(/font-size:\s*var\(--text-sm\)/);
  });
});
