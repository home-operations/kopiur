import { describe, expect, it } from "vitest";

import type { NodeBox } from "./elk";
import { edgeLabel, edgeLabelPlace, polylinePath } from "./geometry";

describe("polylinePath", () => {
  it("moves to the first point and lines to every bend", () => {
    expect(
      polylinePath([
        { x: 0, y: 10 },
        { x: 50, y: 10 },
        { x: 50, y: 90 },
        { x: 120, y: 90 },
      ]),
    ).toBe("M 0 10 L 50 10 L 50 90 L 120 90");
  });

  it("is empty for no points, so a routed-nowhere edge draws nothing rather than a stray dot", () => {
    expect(polylinePath([])).toBe("");
  });
});

/** A plate well away from every route below, so it obstructs nothing by accident. */
const FAR: NodeBox = { x: 4000, y: 4000, width: 232, height: 64 };

/** A label 60px wide, on a board with only this edge on it. */
const place = (
  points: { x: number; y: number }[],
  plates: NodeBox[] = [FAR],
  others: { x: number; y: number }[][] = [],
) =>
  edgeLabelPlace(
    points,
    plates,
    60,
    [points, ...others].map((p) => ({ points: p })),
  );

describe("edgeLabelPlace", () => {
  it("sits above the longest horizontal run, centred on it, clear of the line", () => {
    expect(
      place([
        { x: 0, y: 10 },
        { x: 20, y: 10 },
        { x: 20, y: 30 },
        { x: 400, y: 30 },
      ]),
    ).toEqual({ x: 210, y: 24, anchor: "middle" });
  });

  it("sits beside a vertical run, never across it", () => {
    // Two short ends and one long vertical middle. Centred on that line the
    // label was struck through by it; it starts to the line's right instead.
    const at = place([
      { x: 0, y: 10 },
      { x: 20, y: 10 },
      { x: 20, y: 400 },
      { x: 40, y: 400 },
    ]);
    expect(at).toEqual({ x: 26, y: 209, anchor: "start" });
  });

  it("moves off a segment that runs behind a plate onto one that is clear", () => {
    const plate: NodeBox = { x: 100, y: 0, width: 232, height: 64 };
    const at = place(
      [
        { x: 0, y: 32 },
        { x: 600, y: 32 },
        { x: 600, y: 600 },
      ],
      [plate],
    );
    expect(at).toEqual({ x: 606, y: 320, anchor: "start" });
  });

  it("moves off a run another edge's line would cross the words on", () => {
    // Another edge climbs straight through where the long run's label would
    // sit; the shorter run after the bend is clear.
    const at = place(
      [
        { x: 0, y: 100 },
        { x: 400, y: 100 },
        { x: 400, y: 300 },
        { x: 700, y: 300 },
      ],
      [FAR],
      [
        [
          { x: 200, y: 0 },
          { x: 200, y: 200 },
        ],
      ],
    );
    expect(at).toEqual({ x: 550, y: 294, anchor: "middle" });
  });

  it("does not sit on a horizontal run shorter than the words", () => {
    expect(
      place([
        { x: 0, y: 10 },
        { x: 40, y: 10 },
      ]),
    ).toBeNull();
  });

  it("draws nothing rather than a label the reader cannot trust", () => {
    const plate: NodeBox = { x: 0, y: 0, width: 232, height: 64 };
    expect(
      place(
        [
          { x: 0, y: 32 },
          { x: 200, y: 32 },
        ],
        [plate],
      ),
    ).toBeNull();
  });

  it("has nowhere to sit when the edge has fewer than two points", () => {
    expect(place([])).toBeNull();
    expect(place([{ x: 1, y: 2 }])).toBeNull();
  });
});

describe("edgeLabel", () => {
  const FAR_AWAY: NodeBox = { x: 4000, y: 4000, width: 232, height: 64 };
  const run = [
    { x: 0, y: 100 },
    { x: 400, y: 100 },
  ];
  const lines = (points: { x: number; y: number }[]) => [{ points }];
  const width = (text: string) => text.length * 7;

  it("says the cron and the state together where both fit", () => {
    expect(
      edgeLabel({ label: "H */6 * * *", status: "Failed" }, run, [FAR_AWAY], lines(run), width),
    ).toMatchObject({ text: "H */6 * * * · Failed", x: 200, anchor: "middle" });
  });

  it("keeps the state's word when the whole label does not fit: a failed edge is never colour alone", () => {
    // 70px of line: too short for the cron and the word, long enough for the word.
    const short = [
      { x: 0, y: 100 },
      { x: 70, y: 100 },
    ];
    expect(
      edgeLabel({ label: "H */6 * * *", status: "Failed" }, short, [FAR_AWAY], lines(short), width),
    ).toMatchObject({ text: "Failed" });
  });

  it("still says the state where nothing is clear: beside the line, off every plate", () => {
    // Another edge runs straight through the only place the word would be
    // clear; it is drawn there anyway rather than left out.
    const crossed = [
      { x: 0, y: 100 },
      { x: 30, y: 100 },
    ];
    const other = [
      { x: 15, y: 0 },
      { x: 15, y: 200 },
    ];
    const at = edgeLabel(
      { status: "Failed" },
      crossed,
      [FAR_AWAY],
      [{ points: crossed }, { points: other }],
      width,
    );
    expect(at).toMatchObject({ text: "Failed" });
    // A plate over the middle of the line pushes the word off it.
    const plate: NodeBox = { x: -20, y: 60, width: 80, height: 36 };
    const moved = edgeLabel({ status: "Failed" }, crossed, [plate], lines(crossed), width);
    expect(moved?.text).toBe("Failed");
    expect(moved === null || moved.y < plate.y || moved.y - 14 > plate.y + plate.height).toBe(true);
  });

  it("drops a label that does not fit when there is no state to keep: a healthy edge says nothing", () => {
    const short = [
      { x: 0, y: 100 },
      { x: 30, y: 100 },
    ];
    expect(edgeLabel({ label: "H */6 * * *" }, short, [FAR_AWAY], lines(short), width)).toBeNull();
    expect(edgeLabel({}, run, [FAR_AWAY], lines(run), width)).toBeNull();
  });
});
