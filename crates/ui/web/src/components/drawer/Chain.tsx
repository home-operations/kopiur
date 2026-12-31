import { LampBadge } from "../HealthBadge";
import type { Lamp } from "../health";
import type { InspectTarget } from "../inspect";
import { ObjectRef } from "../ObjectRef";

/** One thing in a step: another resource (opened in the drawer), or text the console cannot name. */
export type ChainItem =
  | { ref: InspectTarget; health?: Lamp | undefined }
  | { text: string; health?: Lamp | undefined };

/** A step of the chain: what the resources in it are to this one ("Fired by"). */
export interface ChainStep {
  label: string;
  items: readonly ChainItem[];
}

export interface ChainProps {
  /** This resource's namespace: references in it are not prefixed with it. */
  namespace?: string | undefined;
  /** What feeds it, outermost first. */
  before: readonly ChainStep[];
  /** What it feeds, nearest first. */
  after: readonly ChainStep[];
}

/**
 * What a resource relates to, as labelled rows: what feeds it ("Fired by"),
 * then what it feeds ("Writes into"), each a plain link with the target's
 * own state beside it. The resource itself is not a step — the panel is
 * already about it. A step with nothing in it is left out rather than drawn
 * empty, and nothing at all is drawn when every step is empty. A reference
 * the console cannot read stays the server's own text — never a link guessed
 * into existence — and so does one the caller may not see, with that said
 * beside it.
 */
export function Chain({ namespace, before, after }: ChainProps) {
  const steps = [...before, ...after].filter((step) => step.items.length > 0);
  if (steps.length === 0) return null;
  return (
    <ul className="relations" aria-label="Where this sits">
      {steps.map((step) => (
        <li key={step.label} className="relations__step" aria-label={step.label}>
          <span className="relations__label">{step.label}</span>
          <ul className="relations__items">
            {step.items.map((item) =>
              "ref" in item ? (
                <li key={`${item.ref.kind}/${item.ref.namespace ?? ""}/${item.ref.name}`}>
                  <ObjectRef
                    kind={item.ref.kind}
                    name={item.ref.name}
                    namespace={item.ref.namespace}
                    contextNamespace={namespace}
                    health={item.health}
                  />
                </li>
              ) : (
                <li key={`text:${item.text}`} className="relations__text">
                  <span className="mono">{item.text}</span>
                  {item.health !== undefined ? <LampBadge lamp={item.health} /> : null}
                </li>
              ),
            )}
          </ul>
        </li>
      ))}
    </ul>
  );
}
