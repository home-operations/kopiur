/**
 * The quiet console's look, ratcheted against the stylesheet.
 *
 * The `kopiur-ui-design` skill (`.claude/skills/kopiur-ui-design/references/rules.md`)
 * says what the console may not look like, and each of these was once all
 * over it: a colour per kind, capitals for labels, a coloured stripe down one
 * side of every card and row, pill and 16px corners, a soft shadow under
 * everything. None of them is a bug a component test can see — jsdom computes
 * no styles, and each instance looks reasonable where it is written — so,
 * like the lamp and focus guards, this reads the stylesheet as text.
 *
 * Every assertion here is a ratchet on *who may write what*, not a snapshot
 * of today's screens: a new rule that reaches for one of these fails the
 * build wherever it is added.
 */

import { describe, expect, it } from "vitest";

import { cssRules, readStyles, stripComments } from "./testing/css";

const CSS = stripComments(readStyles());
const RULES = cssRules(CSS);

/** Every `property: value` declaration of a rule body. */
function declarations(body: string): [string, string][] {
  return body
    .split(";")
    .map((d) => d.trim())
    .filter((d) => d.length > 0)
    .map((d) => {
      const at = d.indexOf(":");
      return [d.slice(0, at).trim(), d.slice(at + 1).trim()] as [string, string];
    });
}

/** `selector { property: value }` for every declaration that matches. */
function offenders(match: (property: string, value: string, selector: string) => boolean) {
  return RULES.flatMap((rule) =>
    declarations(rule.body)
      .filter(([property, value]) => match(property, value, rule.selector))
      .map(([property, value]) => `${rule.selector} { ${property}: ${value} }`),
  );
}

describe("kinds have no colour", () => {
  it("declares and uses no --kind-* token, nor the per-kind alias", () => {
    // Colour means status and nothing else. A kind is one monochrome glyph
    // and its word (`KindGlyph`, `KindName`).
    expect(CSS.match(/--kind-[a-z-]+/g) ?? []).toEqual([]);
    expect(CSS.match(/--kc(?:-bg)?\b/g) ?? []).toEqual([]);
  });

  it("never draws an object differently because of its kind", () => {
    // `data-kind` stays on rows and links as a hook for tests and scripts; a
    // stylesheet rule keyed on it is how a kind would get its colour back.
    expect(RULES.filter((r) => r.selector.includes("[data-kind")).map((r) => r.selector)).toEqual(
      [],
    );
  });
});

describe("no capitals", () => {
  it("never upper-cases or small-caps a label", () => {
    // Labels are sentence case in the muted ink. Capitals shout, and a page
    // of small caps is the look this console was rebuilt to lose.
    expect(
      offenders(
        (property, value) =>
          (property === "text-transform" && value !== "none") ||
          (property.startsWith("font-variant") && value.includes("small-caps")),
      ),
    ).toEqual([]);
  });

  it("never letter-spaces text apart", () => {
    // Wide tracking only ever accompanied the capitals. A heading may tighten
    // (a negative value); nothing widens.
    expect(
      offenders((property, value) => property === "letter-spacing" && !value.startsWith("-")),
    ).toEqual([]);
  });
});

describe("no decorative side stripe", () => {
  const SIDE = /^border-(?:left|right|inline-start|inline-end)(?:-width)?$/;

  /** The widest length in a border value, in px; a token or keyword counts as wide. */
  function borderWidth(value: string): number {
    if (value === "0" || value === "none" || value.startsWith("0 ")) return 0;
    const px = /(\d+(?:\.\d+)?)px/.exec(value);
    if (px !== null) return Number(px[1]);
    return /^(?:thin\b|var\(--line)/.test(value) ? 1 : Number.POSITIVE_INFINITY;
  }

  it("draws no border down one side thicker than a hairline", () => {
    // A hairline divides two panes (the sidebar, the side panel). Anything
    // thicker on one side only is the coloured stripe — on a card, a row, a
    // finding, a chosen answer — whatever colour it wears.
    expect(offenders((property, value) => SIDE.test(property) && borderWidth(value) > 1)).toEqual(
      [],
    );
  });

  it("fakes no stripe with a one-sided inset shadow or a stripe token", () => {
    // `inset 3px 0 0 0 <colour>` is the same stripe by another property. An
    // inset ring (all four sides) and the tab bar's bottom hairline are not.
    expect(
      offenders(
        (property, value) =>
          property === "box-shadow" && /inset\s+-?[1-9]\d*(?:\.\d+)?px\s+0\b/.test(value),
      ),
    ).toEqual([]);
    expect(CSS.match(/--stripe\b/g) ?? []).toEqual([]);
    expect(RULES.filter((r) => r.selector.includes("has-stripe")).map((r) => r.selector)).toEqual(
      [],
    );
  });
});

describe("corners", () => {
  it("are 6px at most: the two radius tokens, or a smaller literal", () => {
    // No pills, no 10–20px cards. `--radius-sm` (4px) and `--radius-md` (6px)
    // are the whole scale; a tiny literal is allowed for a 4px-wide bar.
    const allowed = (value: string) =>
      value === "0" ||
      value === "inherit" ||
      /^var\(--radius-(?:sm|md)\)$/.test(value) ||
      (/^\d+(?:\.\d+)?px$/.test(value) && Number.parseFloat(value) <= 6);
    expect(offenders((property, value) => property.endsWith("radius") && !allowed(value))).toEqual(
      [],
    );
    expect(CSS.match(/--radius-(?!sm\b|md\b)[a-z0-9-]+/g) ?? []).toEqual([]);
  });
});

describe("shadows", () => {
  /**
   * What floats over the page, and so may cast a shadow. Adding to this list
   * is the review moment: a card, a table or a row is not on it, because it
   * sits on the page rather than over it.
   */
  const FLOATING = new Set([
    ".popover__panel",
    ".column-picker__ghost",
    ".side-panel",
    ".side-panel:focus-visible",
    ".toast",
    ".search__results",
    ".identity__panel",
    '.shell[data-nav-open="true"] .sidebar',
    ".skip-link:focus-visible",
  ]);

  it("fall only under things that float", () => {
    const elevated = RULES.filter((rule) =>
      declarations(rule.body).some(
        ([property, value]) =>
          property === "box-shadow" &&
          value !== "none" &&
          !value.startsWith("inset") &&
          value !== "var(--focus-ring)",
      ),
    ).map((rule) => rule.selector);
    expect(elevated.filter((selector) => !FLOATING.has(selector))).toEqual([]);
    // And no stale permission: everything listed still floats.
    expect([...FLOATING].filter((selector) => !elevated.includes(selector))).toEqual([]);
  });

  it("are the one float token, never a literal", () => {
    expect(
      offenders(
        (property, value) =>
          property === "box-shadow" &&
          value !== "none" &&
          !value.startsWith("inset") &&
          !/^var\(--(?:focus-ring|shadow-float)\)(?:, var\(--(?:focus-ring|shadow-float)\))?$/.test(
            value,
          ),
      ),
    ).toEqual([]);
  });
});

describe("the accent", () => {
  it("never colours a link: links are ink, underlined", () => {
    // The accent marks focus, selection and the primary action. A page of
    // accent-coloured names is how it stops meaning any of them.
    const link = RULES.find((r) => r.selector === "a");
    expect(link?.body).toMatch(/color:\s*inherit/);
    expect(
      RULES.filter(
        (r) =>
          /(?:^|[\s,>])a(?:[.:[\s,]|$)|\.row-link|\.ref\b|\.object-name/.test(r.selector) &&
          /(?:^|;)\s*color:\s*var\(--accent(?:-ink)?\)/.test(r.body),
      ).map((r) => r.selector),
    ).toEqual([]);
  });
});
