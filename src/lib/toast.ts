import { reactive } from "vue";

export interface Toast {
  id: number;
  kind: "success" | "error" | "info";
  text: string;
}

export const toasts = reactive<Toast[]>([]);
let nextId = 1;

export function toast(text: string, kind: Toast["kind"] = "info", ms = kind === "error" ? 6000 : 3000) {
  const id = nextId++;
  toasts.push({ id, kind, text });
  setTimeout(() => dismissToast(id), ms);
}

export function dismissToast(id: number) {
  const i = toasts.findIndex((t) => t.id === id);
  if (i >= 0) toasts.splice(i, 1);
}
