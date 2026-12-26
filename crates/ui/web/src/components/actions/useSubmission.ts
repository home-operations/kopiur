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
 * `send` marks the body being submitted; `touched` is called by every edit;
 * `accepted` (wired to the mutation's own success, with the body it carried)
 * resets only when that body is still the one on record.
 */
export function useSubmission<TBody extends object>(reset: () => void) {
  const sent = useRef<TBody | null>(null);
  return {
    send: (body: TBody) => {
      sent.current = body;
    },
    touched: () => {
      sent.current = null;
    },
    accepted: (body: TBody) => {
      if (sent.current !== body) return;
      sent.current = null;
      reset();
    },
  };
}
