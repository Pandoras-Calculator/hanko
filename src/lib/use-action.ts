import { useCallback, useId, useState } from "react";
import { toast } from "sonner";
import { errorText } from "@/api";
import { copyText, errorReport, parseError } from "@/components/error-panel";

/**
 * Wraps an async backend call: busy flag + error toast. The toast can hold steps to follow, so it
 * stays until it is closed, the action works, or the next error replaces it.
 */
export function useAction() {
  const [busy, setBusy] = useState(false);
  const id = useId();
  const run = useCallback(async <T,>(fn: () => Promise<T>, errorTitle = "Something went wrong"): Promise<T | undefined> => {
    setBusy(true);
    try {
      const result = await fn();
      toast.dismiss(id);
      return result;
    } catch (e) {
      const err = parseError(errorText(e), errorTitle);
      toast.error(err.title, {
        id,
        duration: Infinity,
        description: err.body + (err.details ? "\n(Copy to include the details)" : ""),
        action: { label: "Copy", onClick: () => void copyText(errorReport(err)) },
      });
      return undefined;
    } finally {
      setBusy(false);
    }
  }, [id]);
  return { busy, run };
}
