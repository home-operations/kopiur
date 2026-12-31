import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";

import { apiProbe, isApiProblemError } from "../../api/client";
import { queryKeys, recheckBrowseSession } from "../../api/hooks";
import {
  CLIENT_PROBLEM_PREFIX,
  isSessionRequired,
  problemForNetworkFailure,
} from "../../api/problem";
import type { Problem } from "../../api/types";
import { toasts } from "../toast/toasts";
import { downloadInFrame } from "./download";

/** The session was found gone before the file was asked for. */
function sessionEnded(namespace: string, name: string): Problem {
  const what = `The browse session for ${namespace}/${name} has ended.`;
  const why = "A download reads the file through the session's pod, and there is none running.";
  return {
    type: `${CLIENT_PROBLEM_PREFIX}session-ended`,
    title: "No browse session",
    status: 0,
    detail: `${what} ${why}`,
    what,
    why,
    fix: "start a new browse session, then download the file again",
  };
}

/** The download failed, and whatever stopped it had passed by the time it was asked about. */
function didNotStart(label: string): Problem {
  const what = `The download of ${label} did not start.`;
  const why =
    "The server answered with an error the first time and answers with the file now, so whatever stopped it has passed.";
  return {
    type: `${CLIENT_PROBLEM_PREFIX}download-not-started`,
    title: "Download did not start",
    status: 0,
    detail: `${what} ${why}`,
    what,
    why,
    fix: "press Download again",
  };
}

/**
 * Download a file out of a snapshot: re-check the session, then let the
 * browser stream the file in a hidden frame (`download.ts`).
 *
 * The session is asked about first because it is the usual reason a download
 * fails — sessions end at a deadline, and a listing can sit on screen long
 * past it — and asking costs one cheap read where finding out from the file
 * request costs the reader their place. Whatever else goes wrong is reported
 * as a toast with the server's own what / why / fix, and the console stays
 * where it was.
 */
export function useDownload(namespace: string, name: string) {
  const client = useQueryClient();
  const [checking, setChecking] = useState(false);

  const refuse = (label: string, problem: Problem) => {
    toasts.push({ kind: "problem", label: `Download ${label}`, problem });
    if (isSessionRequired(problem)) {
      // The page should say so too, not only the toast.
      void client.invalidateQueries({ queryKey: queryKeys.snapshotSession(namespace, name) });
    }
  };

  const start = async (href: string, label: string): Promise<void> => {
    setChecking(true);
    try {
      const session = await recheckBrowseSession(client, namespace, name);
      if (session === null) {
        refuse(label, sessionEnded(namespace, name));
        return;
      }
      downloadInFrame(href, () => {
        // The frame got a document, so no file came. Ask what did — and when
        // the server answers with the file by now, still say that the click
        // came to nothing: silence would look like a button that does not work.
        void apiProbe(href).then((problem) => {
          refuse(label, problem ?? didNotStart(label));
        });
      });
    } catch (error: unknown) {
      refuse(
        label,
        isApiProblemError(error)
          ? error.problem
          : problemForNetworkFailure({ method: "GET", path: href, cause: error }),
      );
    } finally {
      setChecking(false);
    }
  };

  return { start, checking };
}
