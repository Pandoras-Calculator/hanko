import type { KeyboardEvent } from "react";

const STEPS: Record<string, number> = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 };

/**
 * For the `onKeyDown` of a `role="radiogroup"`: the arrow keys choose the next or previous option, as in every
 * other radio group. Only the chosen option takes Tab (`tabIndex` on the options). Fields between them keep their keys.
 */
export function radioKeys(e: KeyboardEvent<HTMLElement>) {
  const step = STEPS[e.key];
  const from = e.target as HTMLElement;
  if (!step || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey || from.getAttribute("role") !== "radio") return;
  const options = [...e.currentTarget.querySelectorAll<HTMLButtonElement>('[role="radio"]:not(:disabled)')];
  const next = options[(options.indexOf(from as HTMLButtonElement) + step + options.length) % options.length];
  if (!next) return;
  e.preventDefault();
  next.click();
  next.focus();
  // Again later: a field that appears with the choice may take the focus.
  requestAnimationFrame(() => next.focus());
}
