import { getCurrentWindow } from "@tauri-apps/api/window";
import type { Theme } from "./ipc";

const media = window.matchMedia("(prefers-color-scheme: dark)");
let current: Theme = "dark";

function paint() {
  const dark = current === "dark" || (current === "system" && media.matches);
  document.documentElement.classList.toggle("dark", dark);
  document.documentElement.style.colorScheme = dark ? "dark" : "light";
}

media.addEventListener("change", () => {
  if (current === "system") paint();
});

/** Applies the theme to the page and to the native title bar. */
export function applyTheme(theme: Theme) {
  current = theme;
  paint();
  getCurrentWindow()
    .setTheme(theme === "system" ? null : theme)
    .catch(() => {
      /* Title bar theming is cosmetic; ignore failures. */
    });
}
