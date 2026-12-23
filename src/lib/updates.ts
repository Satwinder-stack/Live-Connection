import { ref } from "vue";
import { listen } from "@tauri-apps/api/event";
import { api, type UpdateStatus } from "./ipc";

/** Shared update status, kept current by the backend's "update-status" event. */
export const updateStatus = ref<UpdateStatus | null>(null);

let started = false;

export function watchUpdates() {
  if (started) return;
  started = true;
  void listen<UpdateStatus>("update-status", (e) => {
    updateStatus.value = e.payload;
  });
  void api
    .getUpdateStatus()
    .then((s) => {
      updateStatus.value = s;
    })
    .catch(() => {});
}
