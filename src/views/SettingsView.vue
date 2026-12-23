<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { Copy, Monitor, Moon, Sun } from "lucide-vue-next";
import ToggleSwitch from "../components/ToggleSwitch.vue";
import SecurityCard from "../components/SecurityCard.vue";
import AdminWindowsCard from "../components/AdminWindowsCard.vue";
import { canHost, canUnattended, isMac, loadAppInfo } from "../lib/platform";
import MacPermissionsCard from "../components/MacPermissionsCard.vue";
import UpdateNotice from "../components/UpdateNotice.vue";
import {
  api,
  errorMessage,
  type AppInfo,
  type IdentityInfo,
  type NetworkStatus,
  type Settings,
  type Theme,
} from "../lib/ipc";
import { formatDateTime } from "../lib/format";
import { toast } from "../lib/toast";
import { useSettingsStore } from "../stores/settings";

const store = useSettingsStore();
const s = computed(() => store.settings);

const info = ref<AppInfo | null>(null);
const identity = ref<IdentityInfo | null>(null);
const saving = ref<keyof Settings | null>(null);

const network = ref<NetworkStatus | null>(null);

onMounted(async () => {
  try {
    if (!store.settings) await store.load();
    [info.value, identity.value, network.value] = await Promise.all([
      loadAppInfo(),
      api.getIdentity(),
      api.getNetworkStatus(),
    ]);
  } catch (e) {
    toast(errorMessage(e), "error");
  }
});

async function set<K extends keyof Settings>(key: K, value: Settings[K]) {
  saving.value = key;
  try {
    await store.update({ [key]: value } as Partial<Settings>);
    if (key === "allowIncoming") network.value = await api.getNetworkStatus();
  } catch (e) {
    toast(errorMessage(e), "error");
  } finally {
    saving.value = null;
  }
}

async function copy(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    toast("Copied.", "success");
  } catch {
    toast("Could not copy to the clipboard.", "error");
  }
}

const themes: { value: Theme; label: string; icon: typeof Sun }[] = [
  { value: "dark", label: "Dark", icon: Moon },
  { value: "light", label: "Light", icon: Sun },
  { value: "system", label: "System", icon: Monitor },
];
</script>

<template>
  <h1 class="text-2xl font-semibold tracking-tight" style="font-family: var(--font-display)">Settings</h1>
  <p class="mt-1 text-sm text-zinc-500">Changes are saved immediately. More settings appear as features are added.</p>

  <div v-if="s" class="mt-6 space-y-5">
    <!-- General -->
    <section class="card" aria-labelledby="general">
      <h2 id="general" class="card-title">General</h2>
      <div class="mt-4 divide-y divide-zinc-200 dark:divide-zinc-800">
        <div class="flex items-center justify-between gap-6 pb-4">
          <div>
            <p class="text-sm font-medium">Theme</p>
            <p class="text-xs text-zinc-500">System follows your Windows light/dark setting.</p>
          </div>
          <div class="inline-flex rounded-lg border border-zinc-300 p-0.5 dark:border-zinc-700" role="radiogroup" aria-label="Theme">
            <button
              v-for="t in themes"
              :key="t.value"
              role="radio"
              :aria-checked="s.theme === t.value"
              class="inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 text-sm transition-colors"
              :class="s.theme === t.value ? 'bg-teal-600 text-white' : 'text-zinc-600 hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800'"
              @click="set('theme', t.value)"
            >
              <component :is="t.icon" class="size-3.5" /> {{ t.label }}
            </button>
          </div>
        </div>

        <div class="flex items-center justify-between gap-6 py-4">
          <div>
            <p class="text-sm font-medium">Start with Windows</p>
            <p class="text-xs text-zinc-500">Starts Connected in the system tray when you sign in.</p>
          </div>
          <ToggleSwitch
            label="Start with Windows"
            :model-value="s.startWithWindows"
            :disabled="saving === 'startWithWindows'"
            @update:model-value="set('startWithWindows', $event)"
          />
        </div>

        <div class="flex items-center justify-between gap-6 pt-4">
          <div>
            <p class="text-sm font-medium">Keep running in the system tray</p>
            <p class="text-xs text-zinc-500">
              Closing the window hides Connected instead of quitting. Quit from the tray icon.
            </p>
          </div>
          <ToggleSwitch
            label="Keep running in the system tray"
            :model-value="s.minimizeToTray"
            :disabled="saving === 'minimizeToTray'"
            @update:model-value="set('minimizeToTray', $event)"
          />
        </div>
      </div>
    </section>

    <!-- Connections -->
    <section class="card" aria-labelledby="connections">
      <h2 id="connections" class="card-title">Connections</h2>
      <p v-if="!canHost" class="mt-4 text-sm text-zinc-500">
        This computer can control others, but can't be controlled on this system, so requests to connect to it are declined.
      </p>
      <div v-else class="mt-4 flex items-center justify-between gap-6">
        <div>
          <p class="text-sm font-medium">Allow incoming connection requests</p>
          <p class="text-xs text-zinc-500">
            Other devices can ask to connect. Nothing is shared until you accept each request.
          </p>
        </div>
        <ToggleSwitch
          label="Allow incoming connection requests"
          :model-value="s.allowIncoming"
          :disabled="saving === 'allowIncoming'"
          @update:model-value="set('allowIncoming', $event)"
        />
      </div>
      <dl v-if="network" class="mt-4 grid grid-cols-[10rem_1fr] gap-x-4 gap-y-2 border-t border-zinc-200 pt-4 text-sm dark:border-zinc-800">
        <dt class="text-zinc-500">Network port</dt>
        <dd class="font-mono">{{ network.lan ? `UDP ${network.lan.port}` : "unavailable" }}</dd>
        <dt class="text-zinc-500">Found by ID</dt>
        <dd>{{ network.lan?.discoverable ? "Yes, on your network and Tailscale" : "No — connect by IP address" }}</dd>
        <dt class="text-zinc-500">Over the internet</dt>
        <dd>Through Tailscale, installed and logged in on both computers. Its status is shown on Home.</dd>
      </dl>
    </section>

    <MacPermissionsCard v-if="isMac && canHost" />

    <SecurityCard v-if="canUnattended" />

    <AdminWindowsCard v-if="canUnattended" />

    <!-- About -->
    <section class="card" aria-labelledby="about">
      <h2 id="about" class="card-title">About this installation</h2>
      <dl class="mt-4 grid grid-cols-[10rem_1fr] gap-x-4 gap-y-3 text-sm">
        <dt class="text-zinc-500">Version</dt>
        <dd>{{ info?.version ?? "…" }}</dd>

        <UpdateNotice />

        <dt class="text-zinc-500">Device ID</dt>
        <dd class="selectable font-mono">{{ identity?.deviceIdFormatted ?? "…" }}</dd>

        <dt class="text-zinc-500">Key fingerprint</dt>
        <dd class="selectable font-mono text-xs leading-5" title="Fingerprint of this device's public key. Compare it out loud to verify a device.">
          {{ identity?.publicKeyFingerprint ?? "…" }}
        </dd>

        <dt class="text-zinc-500">ID created</dt>
        <dd>{{ identity ? formatDateTime(identity.createdAt) : "…" }}</dd>

        <dt class="text-zinc-500">Data folder</dt>
        <dd class="flex min-w-0 items-center gap-1">
          <span class="selectable truncate font-mono text-xs" :title="info?.dataDir">{{ info?.dataDir ?? "…" }}</span>
          <button v-if="info" class="icon-btn shrink-0" aria-label="Copy data folder path" @click="copy(info.dataDir)">
            <Copy class="size-3.5" />
          </button>
        </dd>
      </dl>
    </section>
  </div>
</template>
