#!/usr/bin/env python3
"""Check every kopiur-ui-design token pair against WCAG contrast, in both themes.

Parses the CSS block in ../references/tokens.md (the single source), resolves each
`light-dark(light, dark)` colour, and checks the pairs the console actually draws.
Exits 1 if any pair fails, so it can gate a token change.

    python3 .claude/skills/kopiur-ui-design/scripts/check-contrast.py
"""
import pathlib
import re
import sys

TOKENS = pathlib.Path(__file__).resolve().parent.parent / "references" / "tokens.md"
SURFACES = ["bg-canvas", "bg-surface", "bg-inset"]
TINTED = ["failed", "degraded"]


def load():
    css = re.search(r"```css\n(.*?)```", TOKENS.read_text(), re.S).group(1)
    out = {}
    for name, a, b in re.findall(r"--([\w-]+):\s*light-dark\((#[0-9a-fA-F]{6}),\s*(#[0-9a-fA-F]{6})\)", css):
        out[name] = (a, b)
    return out


def lum(h):
    r, g, b = (int(h[i:i + 2], 16) / 255 for i in (1, 3, 5))
    f = lambda c: c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4
    return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b)


def ratio(a, b):
    hi, lo = sorted((lum(a), lum(b)), reverse=True)
    return (hi + 0.05) / (lo + 0.05)


def pairs():
    text, ui = 4.5, 3.0
    for s in SURFACES:
        yield f"fg on {s}", "fg", s, text
        yield f"fg-muted on {s} (labels, quiet states, kind glyphs)", "fg-muted", s, text
        yield f"accent on {s} (focus ring, selected tab)", "accent", s, ui
        yield f"healthy icon on {s}", "health-healthy-fg", s, ui
        for state in TINTED:
            yield f"{state} fg as loud text on {s}", f"health-{state}-fg", s, text
    yield "on-accent on accent (primary button)", "fg-on-accent", "accent", text
    yield "accent-ink on accent-soft (chosen option, subject row)", "accent-ink", "accent-soft", text
    yield "fg on accent-soft", "fg", "accent-soft", text
    yield "fg on selection (selected text)", "fg", "selection", text
    for state in TINTED:
        yield f"{state} badge", f"health-{state}-fg", f"health-{state}-bg", text
        yield f"fg on {state} bg (problem banner)", "fg", f"health-{state}-bg", text
        yield f"fg-muted on {state} bg (problem banner's why)", "fg-muted", f"health-{state}-bg", text
    yield "on-accent on failed fg (destructive confirm button)", "fg-on-accent", "health-failed-fg", text


def main():
    t = load()
    fails = 0
    for label, fg, bg, need in pairs():
        for i, theme in enumerate(("light", "dark")):
            r = ratio(t[fg][i], t[bg][i])
            ok = r >= need
            fails += not ok
            print(f"{'ok  ' if ok else 'FAIL'} {r:5.2f} ≥ {need}  {theme:5}  {label}")
    print(f"\n{fails} failing pair(s)")
    return 1 if fails else 0


if __name__ == "__main__":
    sys.exit(main())
