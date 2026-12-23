import { defineStore } from "pinia";
import { computed, ref } from "vue";
import { api, type SavedDevice } from "../lib/ipc";

export const useDevicesStore = defineStore("devices", () => {
  const items = ref<SavedDevice[]>([]);
  const loaded = ref(false);

  const favorites = computed(() => items.value.filter((d) => d.favorite));

  async function load() {
    items.value = await api.listDevices();
    loaded.value = true;
  }

  function byDeviceId(deviceId: string) {
    return items.value.find((d) => d.deviceId === deviceId);
  }

  async function add(deviceId: string, name: string, favorite: boolean) {
    const d = await api.addDevice(deviceId, name, favorite);
    await load();
    return d;
  }

  async function rename(id: number, name: string) {
    await api.renameDevice(id, name);
    await load();
  }

  async function setFavorite(id: number, favorite: boolean) {
    await api.setDeviceFavorite(id, favorite);
    await load();
  }

  async function remove(id: number) {
    await api.removeDevice(id);
    await load();
  }

  return { items, loaded, favorites, load, byDeviceId, add, rename, setFavorite, remove };
});
