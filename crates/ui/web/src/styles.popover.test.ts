import { describe, expect, it } from "vitest";

import { cssRules, readStyles } from "./testing/css";

/**
 * A popover pinned to the screen (`strategy="fixed"`) is placed by its inline
 * style: `top` or `bottom`, `left` or `right`. Its stylesheet rule resets the
 * other offsets to `auto` — and that only works while no rule that can also
 * match a pinned panel sets one back. When one did (a drawer's foot opening
 * its questions upward with `bottom: calc(100% + 6px)`), a picker inside that
 * question got an inline `top` *and* that `bottom`: a box stretched between
 * two edges further apart than the screen, zero pixels tall. jsdom computes no
 * styles, so only the stylesheet's own text can show it.
 */
const FIXED = '[data-strategy="fixed"]';
const EXEMPT = `:not(${FIXED})`;
const OFFSET = /(?:^|;)\s*(?:top|bottom|left|right|inset|inset-block|inset-inline)\s*:/;

/** Classes, attributes and pseudo-classes: enough to rank these selectors. */
function specificity(selector: string): number {
  return (selector.match(/\.[\w-]+|\[[^\]]+\]|:(?!not\()[\w-]+/g) ?? []).length;
}

describe("a popover pinned to the screen", () => {
  const rules = cssRules(readStyles());
  const reset = rules.find(
    (rule) => rule.selector === `.popover__panel${FIXED}` && /inset\s*:\s*auto/.test(rule.body),
  );

  it("has a rule that clears the offsets its inline style does not set", () => {
    expect(reset).toBeDefined();
  });

  it("is never handed an offset by a rule that outranks that reset", () => {
    if (reset === undefined) throw new Error("no reset rule");
    const offenders = rules
      .filter((rule) => rule !== reset && OFFSET.test(rule.body))
      .flatMap((rule) =>
        rule.selector
          .split(",")
          .map((part) => part.trim())
          .filter((part) => part.includes(".popover__panel") && !part.includes(EXEMPT))
          .filter((part) => {
            const rank = specificity(part);
            const resetRank = specificity(reset.selector);
            return rank > resetRank || (rank === resetRank && rule.at > reset.at);
          }),
      );
    expect(offenders).toEqual([]);
  });
});
