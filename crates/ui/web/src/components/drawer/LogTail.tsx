import { TerminalSquare } from "lucide-react";

import { DrawerSection } from "./DrawerSection";

/**
 * The tail of the mover Job's log, as the server sent it (secret-shaped
 * values already masked server-side). An empty tail is a fact worth stating —
 * the mover wrote nothing — so the section is always rendered, with the
 * caller's words for that absence.
 */
export function LogTail({ lines, emptyNote }: { lines: readonly string[]; emptyNote: string }) {
  return (
    <DrawerSection title="Log tail" icon={TerminalSquare}>
      {lines.length === 0 ? (
        <p className="page__section-note">{emptyNote}</p>
      ) : (
        <>
          <pre className="log-tail" aria-label="Last lines of the mover log">
            {lines.join("\n")}
          </pre>
          <p className="page__section-note">
            The last lines of the mover log, with secret-shaped values redacted by the server. The
            full log is in the Job&apos;s pod while it exists.
          </p>
        </>
      )}
    </DrawerSection>
  );
}
