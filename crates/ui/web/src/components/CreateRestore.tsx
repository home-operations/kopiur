import type { ComponentProps, ComponentType } from "react";

import { RestoreDialog } from "./actions/RestoreDialog";

type DialogProps = ComponentProps<typeof RestoreDialog>;

/**
 * `RestoreDialog` as the Restores page mounts it: the namespace is the page's
 * scope when it has one, and **absent under "all namespaces"** — where the
 * dialog itself asks which namespace to create the restore in.
 *
 * The dialog's own `namespace` prop is being made optional in the dialog
 * rework; until that lands its declared type still requires one, so the
 * widening is stated here, in one place, rather than at the call site. When
 * `RestoreDialog` takes `namespace?: string`, this file is the dialog itself
 * and can be deleted in favour of a direct import.
 */
type AnyScopeProps = Omit<DialogProps, "namespace"> & { namespace?: string | undefined };

const AnyScopeRestoreDialog = RestoreDialog as unknown as ComponentType<AnyScopeProps>;

/** The Restores page's create control, for whatever scope the page is in. */
export function CreateRestore({ namespace }: { namespace: string | undefined }) {
  return <AnyScopeRestoreDialog namespace={namespace} />;
}
