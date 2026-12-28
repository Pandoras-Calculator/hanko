import { useEffect, useState } from "react";
import { api } from "@/api";

/**
 * Whether the private key file at `path` exists (any folder, with or without `.pub`).
 * `null` while checking, for an empty path, or if the check failed. Looks again when `reload` changes.
 */
export function useKeyExists(path: string | undefined | null, reload?: unknown): boolean | null {
  const [state, setState] = useState<{ path: string; exists: boolean | null } | null>(null);
  const p = path?.trim() ?? "";

  useEffect(() => {
    if (!p) return;
    let current = true;
    api
      .sshKeyExists(p)
      .then((exists) => current && setState({ path: p, exists }))
      .catch(() => current && setState({ path: p, exists: null }));
    return () => {
      current = false;
    };
  }, [p, reload]);

  return p && state?.path === p ? state.exists : null;
}
