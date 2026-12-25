import { act, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ME, jsonResponse, mockApi, problemResponse, renderWithClient } from "../test-utils";
import { useRefusal } from "./actions/reason";
import { useCapabilityReason } from "./useCapabilityReason";

function Probe() {
  const reason = useCapabilityReason("media", "createSnapshots");
  const refusal = useRefusal("media", "createSnapshots");
  return (
    <p data-testid="reason">
      {reason ?? "allowed"} / {refusal?.short ?? "allowed"}
    </p>
  );
}

const unavailable = problemResponse({
  type: "urn:kopiur:problem:unavailable",
  title: "Unavailable",
  status: 503,
  detail: "The apiserver did not answer.",
  what: "The apiserver did not answer.",
  why: "It may be restarting.",
  fix: "wait a moment and retry",
});

describe("useCapabilityReason", () => {
  it("says nobody can tell when /me has never answered", async () => {
    mockApi({ "/api/v1/me": unavailable });
    renderWithClient(<Probe />);
    expect(await screen.findByText(/Your permissions could not be read/)).toHaveTextContent(
      "cannot tell",
    );
  });

  it("keeps the last answer when a later /me refresh fails: a blip must not lock every control", async () => {
    let failing = false;
    mockApi({ "/api/v1/me": () => (failing ? unavailable.clone() : jsonResponse(ME)) });
    const { client } = renderWithClient(<Probe />);
    expect(await screen.findByText("allowed / allowed")).toBeInTheDocument();
    failing = true;
    await act(() => client.refetchQueries({ queryKey: ["me"] }));
    expect(client.getQueryState(["me", { namespace: "media" }])?.status).toBe("error");
    // TanStack notifies its observers on a later task; let that land.
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
    expect(screen.getByTestId("reason")).toHaveTextContent("allowed / allowed");
  });
});
