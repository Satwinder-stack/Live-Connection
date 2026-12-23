import { computed, ref } from "vue";
import { api, type AppInfo } from "./ipc";

/** App info (version, OS, whether this computer can be controlled), loaded once. */
export const appInfo = ref<AppInfo | null>(null);
let loading: Promise<AppInfo> | null = null;

export function loadAppInfo(): Promise<AppInfo> {
  loading ??= api.getAppInfo().then((i) => (appInfo.value = i));
  return loading;
}

export const isMac = computed(() => appInfo.value?.platform === "macos");
/** False on systems that can only control others: hide host-only settings. */
export const canHost = computed(() => appInfo.value?.canHost ?? true);
/** Unattended access (Windows only so far). */
export const canUnattended = computed(() => appInfo.value?.canUnattended ?? true);
