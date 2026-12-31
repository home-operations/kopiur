import { useRouter, useRouterState } from "@tanstack/react-router";
import { ChevronsUpDown } from "lucide-react";
import { useState } from "react";

import { PickerOptions } from "../PickerOptions";
import { useNamespaceOptions } from "../namespaceOptions";
import { Popover } from "../Popover";
import { useCurrentNamespace } from "../../util/namespace";

/** The current search with `namespace` set (or removed for cluster-wide), as a query string. */
function withNamespace(search: Record<string, unknown>, namespace: string | undefined): string {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(search)) {
    if (key === "namespace" || key === "offset" || value === undefined || value === null) continue;
    params.set(key, typeof value === "string" ? value : JSON.stringify(value));
  }
  if (namespace !== undefined) params.set("namespace", namespace);
  const query = params.toString();
  return query.length > 0 ? `?${query}` : "";
}

/**
 * The namespace scope, switched like a workspace: it frames the whole app.
 * A `Popover` under the button, opening onto its filter field.
 *
 * The list is `PickerOptions` over `useNamespaceOptions`, the same one every
 * namespace field in a form opens. Choosing one keeps the current page and
 * its filters (but not its page offset). The list says when it is loading or
 * could not be read, and a long one scrolls inside the panel.
 */
export function NamespaceSwitcher() {
  const router = useRouter();
  const location = useRouterState({ select: (s) => s.location });
  const current = useCurrentNamespace();
  const [open, setOpen] = useState(false);
  const { options, total, status } = useNamespaceOptions(open);

  const choose = (namespace: string | undefined) => {
    void router.navigate({
      href: `${location.pathname}${withNamespace(location.search as Record<string, unknown>, namespace)}`,
    });
  };

  const scope = current ?? "all namespaces";

  return (
    <div className="ns-switcher">
      <Popover
        label="Choose a namespace"
        open={open}
        onOpenChange={setOpen}
        className="ns-switcher__panel"
        initialFocus="input[type=search]"
        trigger={(props) => (
          <button
            type="button"
            className="ns-switcher__button"
            {...props}
            aria-label={`Namespace: ${scope}`}
          >
            {/* "all namespaces" says what it is; the label would only take
                the room its last letters need. */}
            {current !== undefined ? <span className="ns-switcher__hint">Namespace</span> : null}
            <span className="ns-switcher__scope" title={scope}>
              {scope}
            </span>
            <ChevronsUpDown size={14} strokeWidth={2} aria-hidden="true" />
          </button>
        )}
      >
        {(close) => (
          <PickerOptions
            options={options}
            selected={current === undefined ? [] : [current]}
            empty={{ label: "all namespaces", meta: total, initial: "*" }}
            emptyChosen={current === undefined}
            onEmpty={() => {
              choose(undefined);
              close();
            }}
            search={{ noun: "namespaces" }}
            status={status}
            // A caller who may not list namespaces still knows the one they
            // work in: when the list is refused, a typed name is taken.
            freeform={status?.state === "failed"}
            onChoose={(namespace) => {
              choose(namespace);
              close();
            }}
          />
        )}
      </Popover>
    </div>
  );
}
