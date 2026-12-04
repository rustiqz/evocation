// Theme choices are kept separate from the DOM so first-visit and toggle
// behaviour stay small and testable.
export function initialTheme(saved, prefersLight) {
  if (saved === "light" || saved === "dark") return saved;
  return prefersLight ? "light" : "dark";
}

export function nextTheme(current) {
  return current === "light" ? "dark" : "light";
}
