import { screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { renderWithRouter } from "../test-utils";
import { ObjectCell } from "./ObjectCell";

describe("ObjectCell", () => {
  it("renders an InspectLink to the inspect target with class row-link", async () => {
    renderWithRouter(<ObjectCell kind="snapshotPolicy" name="nightly" namespace="media" />);
    const link = await screen.findByRole("link", { name: "nightly" });
    expect(link).toHaveClass("row-link");
    expect(link).toHaveClass("mono");
    expect(link.getAttribute("href")).toContain("inspect=snapshot-policy%2Fmedia%2Fnightly");
  });

  it("renders the namespace only when non-empty", async () => {
    const { container, unmount } = renderWithRouter(
      <ObjectCell kind="snapshot" name="nightly-1" namespace="media" />,
    );
    await screen.findByRole("link", { name: "nightly-1" });
    expect(container.querySelector(".table__namespace")).toHaveTextContent("media");
    unmount();

    for (const absent of ["", null, undefined]) {
      const view = renderWithRouter(
        <ObjectCell kind="clusterRepository" name="shared" namespace={absent} />,
      );
      await screen.findByRole("link", { name: "shared" });
      expect(view.container.querySelector(".table__namespace")).toBeNull();
      view.unmount();
    }
  });

  it("renders children, and the kind's name when asked", async () => {
    const { container } = renderWithRouter(
      <ObjectCell kind="repository" name="nas" namespace="media" showKindName>
        <span className="table__note">admits media</span>
      </ObjectCell>,
    );
    await screen.findByRole("link", { name: "nas" });
    expect(container.querySelector(".table__note")).toHaveTextContent("admits media");
    expect(container.querySelector(".kind-name")).not.toBeNull();
  });

  it("renders no .label-strip__name: the name is never ellipsised", async () => {
    const { container } = renderWithRouter(
      <ObjectCell kind="restore" name="restore-a-very-long-name" namespace="media" />,
    );
    await screen.findByRole("link", { name: "restore-a-very-long-name" });
    expect(container.querySelector(".label-strip__name")).toBeNull();
    expect(container.querySelector(".label-strip")).toBeNull();
  });
});
