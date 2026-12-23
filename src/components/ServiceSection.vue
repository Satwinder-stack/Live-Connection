<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { api, errorMessage, type ServiceView } from "../lib/ipc";
import { toast } from "../lib/toast";

/** Unattended access is switched on (installing is only offered then). */
const props = defineProps<{ unattendedOn: boolean }>();

const svc = ref<ServiceView | null>(null);
const busy = ref(false);

onMounted(async () => {
  svc.value = await api.getServiceStatus();
});

const visible = computed(() => !!svc.value?.supported && (svc.value.installed || svc.value.installerFound));
const stateText = computed(() => {
  const s = svc.value;
  if (!s?.installed) return "Not installed. Unattended access works while Connected is open and you are signed in.";
  const running = s.state === "running" ? "running" : s.state ?? "unknown";
  const start = s.startType === "automatic" ? ", starts with Windows" : "";
  return `Installed (${running}${start}).`;
});

async function act(kind: "install" | "uninstall") {
  busy.value = true;
  try {
    // Windows asks for administrator approval; nothing changes if it is declined.
    svc.value = kind === "install" ? await api.installService() : await api.uninstallService();
    toast(kind === "install" ? "Service installed." : "Service removed.", "success");
  } catch (e) {
    toast(errorMessage(e), "error");
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <div v-if="visible && svc" class="mt-4 border-t border-zinc-200 pt-4 dark:border-zinc-800">
    <p class="text-sm font-medium">Keep available after restarts</p>
    <p class="mt-1 text-xs text-zinc-500">
      The "Connected Unattended Access" Windows service starts Connected for you after a restart or sign-out, with its
      tray icon and red bar as usual. Installing it needs administrator approval.
    </p>
    <div class="mt-2 flex flex-wrap items-center gap-3 text-sm">
      <span>{{ stateText }}</span>
      <span v-if="svc.thisIsAgent" class="text-zinc-500">(this window was started by the service)</span>
      <button
        v-if="!svc.installed"
        class="btn-secondary"
        :disabled="busy || !props.unattendedOn || !svc.installerFound"
        :title="props.unattendedOn ? '' : 'Turn on unattended access first'"
        @click="act('install')"
      >
        Install service
      </button>
      <button v-else class="btn-secondary" :disabled="busy" @click="act('uninstall')">Remove service</button>
    </div>
  </div>
</template>
