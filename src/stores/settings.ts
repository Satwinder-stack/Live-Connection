import { defineStore } from "pinia";
import { ref } from "vue";
import { api, type Settings } from "../lib/ipc";
import { applyTheme } from "../lib/theme";

export const useSettingsStore = defineStore("settings", () => {
  const settings = ref<Settings | null>(null);

  async function load() {
    settings.value = await api.getSettings();
    applyTheme(settings.value.theme);
  }

  /** Saves a change. On failure the stored value is unchanged and the error is rethrown. */
  async function update(patch: Partial<Settings>) {
    if (!settings.value) await load();
    const saved = await api.updateSettings({ ...settings.value!, ...patch });
    settings.value = saved;
    applyTheme(saved.theme);
    return saved;
  }

  return { settings, load, update };
});
