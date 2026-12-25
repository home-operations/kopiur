import { useNamespaces } from "../api/hooks";
import type { PickerOption, PickerStatus } from "./PickerOptions";
import { pickerStatus } from "./pickerStatus";

/**
 * The namespaces the caller may see, with their object counts, as picker
 * options — the one list the shell's switcher and every namespace field show.
 * Fetched only once `enabled`; loading or a refusal leaves it empty, and the
 * empty choice (all namespaces, or a field's default) is always valid.
 * `status` says which of the two it is, for the list to say in turn. The
 * namespaces stay listed through a refresh that fails.
 */
export function useNamespaceOptions(enabled: boolean): {
  options: PickerOption[];
  total: number | undefined;
  status: PickerStatus | undefined;
} {
  const namespaces = useNamespaces({ enabled });
  const listed = namespaces.data ?? [];
  return {
    options: listed.map((ns) => ({
      value: ns.name,
      label: ns.name,
      initial: ns.name.charAt(0),
      meta: ns.objects,
    })),
    total:
      namespaces.data !== undefined ? listed.reduce((sum, ns) => sum + ns.objects, 0) : undefined,
    status: pickerStatus(namespaces),
  };
}
