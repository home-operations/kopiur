# Tokens

The single source for every colour, size, radius, shadow and motion value. The
block below is copied verbatim into `crates/ui/web/src/styles/tokens.css`
(`styles.tokens.test.ts` fails if they drift). To change a token: edit it here,
run `scripts/check-contrast.py`, copy the block.

```css
:root {
  color-scheme: light dark;

  /* ---- type: the system stack, no web fonts ---- */
  --font-sans: ui-sans-serif, system-ui, "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif;
  --font-mono: ui-monospace, "SF Mono", Menlo, Consolas, "Liberation Mono", monospace;
  --text-xs: 0.75rem; /* 12px  labels, table heads, meta            */
  --text-sm: 0.8125rem; /* 13px  table cells, controls, names         */
  --text-md: 0.875rem; /* 14px  body                                 */
  --text-lg: 1rem; /* 16px  verdict sentence, drawer title       */
  --text-xl: 1.25rem; /* 20px  page title                           */
  --weight-regular: 400;
  --weight-medium: 500;
  --weight-semibold: 600;
  --leading-dense: 1.35;
  --leading-prose: 1.5;

  /* ---- space (4px base) ---- */
  --space-1: 0.25rem;
  --space-2: 0.5rem;
  --space-3: 0.75rem;
  --space-4: 1rem;
  --space-5: 1.5rem;
  --space-6: 2rem;
  --space-7: 3rem;

  /* ---- shape: two corners, nothing rounder ---- */
  --radius-sm: 4px; /* badges, inline code, small controls        */
  --radius-md: 6px; /* buttons, inputs, popovers, the side panel  */

  /* ---- layout ---- */
  --sidebar-width: 240px;
  --control-h: 28px; /* buttons, inputs, pickers                   */
  --row-pad: 7px; /* a table row's top and bottom padding       */
  --drawer-width: 50vw; /* the side panel; set inline once resized    */
  --drawer-min: 360px;
  --drawer-max: 85vw;

  /* ---- motion ---- */
  --ease-out: cubic-bezier(0.16, 1, 0.3, 1);
  --dur-fast: 120ms;
  --dur-base: 180ms;

  /* ---- surfaces and ink: neutral greys ---- */
  --bg-canvas: light-dark(#ffffff, #121212);
  --bg-surface: light-dark(#ffffff, #1e1e1e);
  --bg-inset: light-dark(#f5f5f5, #1a1a1a);
  --bg-hover: light-dark(rgb(0 0 0 / 0.04), rgb(255 255 255 / 0.05));
  --bg-active: light-dark(rgb(0 0 0 / 0.07), rgb(255 255 255 / 0.09));
  --fg: light-dark(#171717, #ececec);
  --fg-muted: light-dark(#636363, #a3a3a3);
  --fg-on-accent: light-dark(#ffffff, #121212);
  --line: light-dark(#e6e6e6, #2a2a2a);
  --line-strong: light-dark(#c4c4c4, #444444);

  /* ---- accent: focus, selection, the primary action — nothing else ---- */
  --accent: light-dark(#2b5fc7, #82a9f5);
  --accent-ink: light-dark(#234fa8, #9dbcf8);
  --accent-soft: light-dark(#ebf1fc, #1c2637);
  --selection: light-dark(#cfdffa, #2c4470);

  /* ---- depth: only on things that float ---- */
  --shadow-ink: light-dark(rgb(0 0 0 / 0.18), rgb(0 0 0 / 0.6));
  --shadow-float: 0 8px 24px -8px var(--shadow-ink);
  --scrim: light-dark(rgb(0 0 0 / 0.28), rgb(0 0 0 / 0.55));
  --focus-ring: 0 0 0 2px var(--bg-canvas), 0 0 0 4px var(--accent);

  /* ---- status: the only other colour. Healthy is ink on an icon; only
     failed and degraded get a tinted badge (fg on bg). ---- */
  --health-healthy-fg: light-dark(#1a7f37, #57c38b);
  --health-failed-fg: light-dark(#b42318, #ff9389);
  --health-failed-bg: light-dark(#fdecea, #3b1a17);
  --health-degraded-fg: light-dark(#8a4b00, #f2b84b);
  --health-degraded-bg: light-dark(#fcefd3, #33270d);

  /* ---- skeleton ---- */
  --skeleton-base: light-dark(#ececec, #242424);
  --skeleton-sheen: light-dark(#f6f6f6, #303030);
}
```

## What the colours are for

| Family  | Tokens                                                                                       | Used for — and nothing else                                                                                                                                                                                                                                        |
| ------- | -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Neutral | `--bg-*`, `--fg`, `--fg-muted`, `--line`, `--line-strong`                                    | everything by default. Pure greys, no tint. `--bg-canvas` is the page; `--bg-inset` the sidebar, a fix plate, a log; `--bg-surface` what floats (drawer, popover, toast) and controls                                                                              |
| Accent  | `--accent` (`#2b5fc7` light, `#82a9f5` dark), `--accent-ink`, `--accent-soft`, `--selection` | the focus ring, the selected thing (current tab, chosen option, a filter that is on, the subject row), the one primary button, a chart's single series. **Never a link, a label, an icon or a kind.**                                                              |
| Status  | `--health-failed-*`, `--health-degraded-*`, `--health-healthy-fg`                            | a state, always with its icon and word. Failed and degraded have a `-bg` for the tinted badge; healthy is only ever an icon's colour, spent in a few places (the overview verdict, a toast). Pending, unknown and suspended have no colour: they are `--fg-muted`. |

There is no fourth family. A kind has no colour (`kinds.md`).

## Contrast

`scripts/check-contrast.py` checks every pair the console draws against WCAG AA
(4.5:1 text, 3:1 for the focus ring) in both themes, and `ui-check` runs it.
Borders (`--line`, `--line-strong`) are dividers, not the only carrier of a
control's boundary, and are not held to 3:1.

## Scale in use

- **Type:** 13px for tables, controls and names; 14px body; 12px labels and
  meta; 16px the verdict sentence and a drawer's title; 20px the page title.
  Three weights. Labels are sentence case, never capitals or letter-spaced.
- **Rows:** a table row is `--row-pad` above and below one 13px line (about
  32px); a control is `--control-h` tall. At 1440x900 the snapshot list shows
  16 or more rows.
- **Corners:** `--radius-sm` (badges, code, options) and `--radius-md`
  (buttons, inputs, popovers). Nothing rounder; no pills.
- **Shadow:** `--shadow-float`, only under what floats over the page (drawer,
  popover, toast, search results). Nothing that sits on the page has one.
- **Space:** 24px page gutters, 12px cell padding, 24px between page sections.
