import { useRef } from "react";

/**
 * Ties a form's reset to the one submission that earned it.
 *
 * A form that asks a data-costly question (`pin`, `overwrite`) forgets its
 * answers once the action is accepted, so the next one is asked afresh. Two
 * things make "once it is accepted" harder than it sounds:
 *
 * - **When.** At acceptance — the moment the server's answer arrives — not
 *   when the mutation has finished settling, which waits on every refetch it
 *   triggers. Reopened in that gap, the form would still show the last
 *   answer, ready to be confirmed again.
 * - **Which.** Only the submission that was accepted, and only if the form
 *   has not been touched since it was sent. Someone who reopens the form
 *   while the request is in flight and starts on the next one must not have
 *   it wiped when the first comes back.
 *
 * - **The costly answer goes regardless.** Editing some other field after
 *   sending keeps that edit — but it must not keep the last submission's
 *   `overwrite: yes` or `pin` alive as the next one's starting answer. Unless
 *   that very question was answered again after sending, it is cleared.
 *
 * `send` marks the body being submitted; `touched` is called by every edit
 * (`costly` when the edit answers the data-costly question itself);
 * `accepted` (wired to the mutation's own success, with the body it carried)
 * acts only when that body is the one on record: a full `reset` if nothing
 * was edited since, else `clearCostly` unless the costly question was
 * re-answered.
 */
export function useSubmission<TBody extends object>(reset: () => void, clearCostly: () => void) {
  const sent = useRef<{ body: TBody; edited: boolean; reanswered: boolean } | null>(null);
  return {
    send: (body: TBody) => {
      sent.current = { body, edited: false, reanswered: false };
    },
    touched: (costly = false) => {
      if (sent.current === null) return;
      sent.current.edited = true;
      if (costly) sent.current.reanswered = true;
    },
    accepted: (body: TBody) => {
      const submission = sent.current;
      if (submission?.body !== body) return;
      sent.current = null;
      if (!submission.edited) reset();
      else if (!submission.reanswered) clearCostly();
    },
  };
}
