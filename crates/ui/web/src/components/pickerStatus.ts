import type { PickerStatus } from "./PickerOptions";
import { type ReadLike, readState } from "./readState";

/** As much of a query result as a picker's status reads. */
export interface PickerRead extends ReadLike<unknown> {
  /** Fetching for the first time: a read that is merely not enabled is not loading. */
  isLoading: boolean;
  refetch: () => unknown;
}

/**
 * Where a picker's options stand, from the reads they come from: failed if
 * any read failed with nothing to show for it (the first one, with its
 * retry), loading if any is still on its first fetch, otherwise settled.
 *
 * A read that failed over an answer it already holds is not a failure here:
 * the options from that answer are still listed (`readState.ts`).
 */
export function pickerStatus(...reads: readonly PickerRead[]): PickerStatus | undefined {
  for (const read of reads) {
    const state = readState(read);
    if (state.state === "failed") {
      return { state: "failed", what: state.problem.what, onRetry: () => void read.refetch() };
    }
  }
  return reads.some((read) => read.isLoading) ? { state: "loading" } : undefined;
}
