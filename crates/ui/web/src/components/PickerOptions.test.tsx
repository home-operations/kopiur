import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { type PickerOption, PickerOptions, type PickerStatus } from "./PickerOptions";

const NAMESPACES: PickerOption[] = [
  { value: "media", label: "media" },
  { value: "media-archive", label: "media-archive" },
  { value: "billing", label: "billing" },
];

function mount(
  over: {
    options?: readonly PickerOption[];
    status?: PickerStatus;
    freeform?: boolean;
    onChoose?: (value: string, option?: PickerOption) => void;
  } = {},
) {
  const onChoose = over.onChoose ?? vi.fn();
  render(
    <PickerOptions
      options={over.options ?? NAMESPACES}
      selected={[]}
      onChoose={onChoose}
      search={{ noun: "namespaces" }}
      freeform={over.freeform ?? false}
      status={over.status}
    />,
  );
  return { onChoose, filter: screen.getByRole("searchbox", { name: "Filter namespaces" }) };
}

const options = () =>
  Array.from(document.querySelectorAll(".picker__option")).map((node) => node.textContent);

describe("PickerOptions — Enter in the filter", () => {
  it("takes the exact match even when a longer name also matches", async () => {
    const { onChoose, filter } = mount();
    await userEvent.type(filter, "media{Enter}");
    expect(options()).toEqual(["media", "media-archive"]);
    expect(onChoose).toHaveBeenCalledExactlyOnceWith("media", NAMESPACES[0]);
  });

  it("takes an exact match whatever its case, when only one option is spelled that way", async () => {
    const { onChoose, filter } = mount();
    await userEvent.type(filter, "MEDIA{Enter}");
    expect(onChoose).toHaveBeenCalledExactlyOnceWith("media", NAMESPACES[0]);
  });

  it("still takes the only match", async () => {
    const { onChoose, filter } = mount();
    await userEvent.type(filter, "bill{Enter}");
    expect(onChoose).toHaveBeenCalledExactlyOnceWith("billing", NAMESPACES[2]);
  });

  it("takes nothing when several match and none exactly", async () => {
    const { onChoose, filter } = mount();
    await userEvent.type(filter, "med{Enter}");
    expect(onChoose).not.toHaveBeenCalled();
  });

  it("prefers a listed exact match to the typed text in a freeform list", async () => {
    const { onChoose, filter } = mount({ freeform: true });
    await userEvent.type(filter, "media{Enter}");
    expect(onChoose).toHaveBeenCalledExactlyOnceWith("media", NAMESPACES[0]);
  });
});

describe("PickerOptions — a list with nothing in it says why", () => {
  it("says it is loading", () => {
    mount({ options: [], status: { state: "loading" } });
    expect(screen.getByRole("status")).toHaveTextContent("Loading namespaces…");
  });

  it("says the read failed, with what the server said and a retry", async () => {
    const onRetry = vi.fn();
    mount({
      options: [],
      status: { state: "failed", what: "The apiserver did not answer.", onRetry },
    });
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Could not load namespaces. The apiserver did not answer.",
    );
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it("says nothing matches what was typed, and names it", async () => {
    const { filter } = mount();
    await userEvent.type(filter, "zzz");
    expect(options()).toEqual([]);
    expect(screen.getByRole("status")).toHaveTextContent("No namespaces match “zzz”.");
  });

  it("says there is nothing to choose from when the list really is empty", () => {
    mount({ options: [] });
    expect(screen.getByRole("status")).toHaveTextContent("No namespaces to choose from.");
  });

  it("still offers the typed name in a freeform list, beside saying nothing listed matches", async () => {
    const { filter } = mount({ freeform: true });
    await userEvent.type(filter, "zzz");
    expect(options()).toEqual(["zzznot listed"]);
    expect(screen.getByRole("status")).toHaveTextContent("No namespaces match “zzz”.");
  });

  it("says nothing extra when there are choices to show", () => {
    mount();
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("keeps showing what it has while more is loading, and says so", async () => {
    const { filter } = mount({ status: { state: "loading" } });
    expect(options()).toHaveLength(3);
    await userEvent.type(filter, "zzz");
    // Not "no match" yet: the server is still being asked for this name.
    expect(screen.getByRole("status")).toHaveTextContent("Loading namespaces…");
  });
});
