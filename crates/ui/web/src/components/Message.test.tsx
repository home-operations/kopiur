import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Message } from "./Message";

function draw(text: string) {
  const { container } = render(
    <p>
      <Message text={text} />
    </p>,
  );
  return container.querySelector("p") as HTMLElement;
}

describe("Message", () => {
  it("draws a backticked span as code and drops the backticks", () => {
    const p = draw("namespace `billing` has not opted in; see `spec.mover`.");
    expect(p).toHaveTextContent("namespace billing has not opted in; see spec.mover.");
    expect([...p.querySelectorAll("code")].map((code) => code.textContent)).toEqual([
      "billing",
      "spec.mover",
    ]);
  });

  it("leaves a message without backticks exactly as written", () => {
    const p = draw("no snapshot matched the restore source");
    expect(p.textContent).toBe("no snapshot matched the restore source");
    expect(p.querySelector("code")).toBeNull();
  });

  it("keeps an unpaired backtick as a character rather than swallowing the rest", () => {
    const p = draw("run `kubectl get` then use ` sparingly");
    expect(p.textContent).toBe("run kubectl get then use ` sparingly");
    expect(p.querySelectorAll("code")).toHaveLength(1);
  });

  it("keeps an empty pair as typed", () => {
    expect(draw("an empty `` pair").textContent).toBe("an empty `` pair");
  });

  it("never turns the server's text into markup", () => {
    // A message is data. Whatever it contains is text — inside a code span
    // as much as outside one.
    const p = draw('bad `<img src=x onerror="alert(1)">` and <script>alert(2)</script>');
    expect(p.querySelector("img, script")).toBeNull();
    expect(p.querySelector("code")?.textContent).toBe('<img src=x onerror="alert(1)">');
    expect(p.textContent).toContain("<script>alert(2)</script>");
  });
});
