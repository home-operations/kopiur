import { screen, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { calledPaths, jsonResponse, mockApi, mountApp } from "../test-utils";
import { namespaceFromSearch, namespaceFromSearchString } from "./namespace";

describe("namespaceFromSearch", () => {
  it("reads a namespace name", () => {
    expect(namespaceFromSearch({ namespace: "media" })).toBe("media");
  });

  it("is cluster-wide when there is none, or it is empty", () => {
    expect(namespaceFromSearch({})).toBeUndefined();
    expect(namespaceFromSearch({ namespace: "" })).toBeUndefined();
    expect(namespaceFromSearch(null)).toBeUndefined();
    expect(namespaceFromSearch("namespace=media")).toBeUndefined();
  });

  it("reads an all-digit name the router parsed as a number", () => {
    // `?namespace=123` reaches here as the number 123: the router reads each
    // value as JSON. Dropping it would silently show EVERY namespace.
    expect(namespaceFromSearch({ namespace: 123 })).toBe("123");
    expect(namespaceFromSearch({ namespace: 0 })).toBe("0");
  });

  it("reads the other names JSON has its own meaning for", () => {
    expect(namespaceFromSearch({ namespace: true })).toBe("true");
    expect(namespaceFromSearch({ namespace: false })).toBe("false");
    expect(namespaceFromSearch({ namespace: null })).toBe("null");
  });

  it("does not invent a namespace out of a value that is not a name", () => {
    expect(namespaceFromSearch({ namespace: { a: 1 } })).toBeUndefined();
    expect(namespaceFromSearch({ namespace: ["media"] })).toBeUndefined();
    expect(namespaceFromSearch({ namespace: Number.NaN })).toBeUndefined();
  });
});

describe("namespaceFromSearchString", () => {
  it.each([
    ["?namespace=media", "media"],
    ["?namespace=123", "123"],
    // Exactly as typed: a number would lose these.
    ["?namespace=007", "007"],
    ["?namespace=1e3", "1e3"],
    ["?namespace=12345678901234567890", "12345678901234567890"],
    ["?namespace=true", "true"],
    // What the router itself writes for a name that would otherwise parse.
    ["?namespace=%22123%22", "123"],
    ["?inspect=x&namespace=media-2", "media-2"],
  ])("reads %s as %s", (search, expected) => {
    expect(namespaceFromSearchString(search)).toBe(expected);
  });

  it("is cluster-wide when there is none, or it is empty", () => {
    expect(namespaceFromSearchString("")).toBeUndefined();
    expect(namespaceFromSearchString("?namespace=")).toBeUndefined();
    expect(namespaceFromSearchString("?inspect=x")).toBeUndefined();
  });
});

describe("an all-digit namespace in the address", () => {
  it.each(["123", "007"])("scopes every read to %s rather than to all namespaces", async (ns) => {
    mockApi({ "/api/v1/policies": jsonResponse([]) });
    mountApp(`/policies?namespace=${ns}`);
    expect(await screen.findByText(`No policies in ${ns}`)).toBeInTheDocument();
    await waitFor(() => {
      expect(calledPaths()).toContain(`/api/v1/policies?namespace=${ns}`);
    });
    expect(calledPaths()).not.toContain("/api/v1/policies");
    expect(calledPaths()).toContain(`/api/v1/me?namespace=${ns}`);
  });
});

describe("the router's own reading of the address", () => {
  it.each(["1e3", "007", "true", "12345678901234567890"])(
    "hands every route %s as the name it is, so none of them can read it lossily",
    async (ns) => {
      mockApi({ "/api/v1/policies": jsonResponse([]) });
      const { router } = mountApp(`/policies?namespace=${ns}`);
      await screen.findByText(`No policies in ${ns}`);
      expect(router.state.location.search).toEqual({ namespace: ns });
    },
  );

  it("keeps it exact through a redirect that rebuilds the address", async () => {
    mockApi({ "/api/v1/graph": jsonResponse({ nodes: [], edges: [], generatedAt: "" }) });
    const { router } = mountApp("/topology?namespace=1e3&node=Repository%2Fmedia%2Fnas");
    await waitFor(() => {
      expect(router.state.location.search).toEqual({
        namespace: "1e3",
        inspect: "repository/media/nas",
      });
    });
    expect(calledPaths()).toContain("/api/v1/graph?namespace=1e3");
  });

  it("leaves every other search value parsed as before", async () => {
    mockApi({ "/api/v1/policies": jsonResponse([]) });
    const { router } = mountApp("/browse?namespace=media&offset=40&snapshot=media%2Fnightly-1");
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ namespace: "media", offset: 40 });
    });
  });
});
