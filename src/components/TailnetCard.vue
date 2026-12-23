<script setup lang="ts">
// Tailscale (ADR-004): how this PC reaches the user's other PCs over the internet.
// Shows the local Tailscale client's state with a plain next step, and lists the tailnet's
// devices so one can be picked for the Connect box.
import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import { Globe, Loader2, RefreshCw } from "lucide-vue-next";
import { api, errorMessage, type TailnetStatus } from "../lib/ipc";

const props = defineProps<{ disabled?: boolean }>();
const emit = defineEmits<{ use: [address: string] }>();

const status = ref<TailnetStatus | null>(null);
const loading = ref(false);
const failed = ref<string | null>(null);

async function refresh() {
  if (loading.value) return;
  loading.value = true;
  try {
    status.value = await api.getTailnetStatus();
    failed.value = null;
  } catch (e) {
    failed.value = errorMessage(e);
  } finally {
    loading.value = false;
  }
}

let timer: number | undefined;
onMounted(() => {
  refresh();
  timer = window.setInterval(refresh, 15_000);
});
onBeforeUnmount(() => window.clearInterval(timer));

// Online first, then by name; the list from Rust is already sorted by name.
const peers = computed(() => [...(status.value?.peers ?? [])].sort((a, b) => Number(b.online) - Number(a.online)));
const onlineCount = computed(() => status.value?.peers.filter((p) => p.online).length ?? 0);

const hint: Record<string, string> = {
  notInstalled:
    "Tailscale isn't installed. To connect over the internet, install Tailscale (free, tailscale.com/download) on both computers and log in with the same account.",
  needsLogin: "Tailscale is installed but not logged in. Open Tailscale from the system tray and log in with the same account on both computers.",
  stopped: "Tailscale is turned off. Turn it on from the Tailscale icon in the system tray.",
  needsApproval: "This computer is waiting for approval in your Tailscale admin console.",
  serviceDown: "The Tailscale service isn't running. Restart Tailscale, or restart the computer.",
  starting: "Tailscale is connecting…",
};
</script>

<template>
  <section class="card mt-5" aria-labelledby="tailnet">
    <div class="flex items-center justify-between">
      <h2 id="tailnet" class="card-title flex items-center gap-2"><Globe class="size-4" /> Over the internet (Tailscale)</h2>
      <button class="icon-btn" aria-label="Refresh Tailscale status" :disabled="loading" @click="refresh">
        <Loader2 v-if="loading" class="size-4 animate-spin" />
        <RefreshCw v-else class="size-4" />
      </button>
    </div>

    <p v-if="failed" class="mt-3 text-sm text-red-500">{{ failed }}</p>
    <p v-else-if="!status" class="mt-3 text-sm text-zinc-500">Checking Tailscale…</p>

    <template v-else-if="status.state === 'running'">
      <p class="mt-3 text-sm">
        <span class="font-medium text-teal-600 dark:text-teal-400">Connected</span>
        <span class="text-zinc-500">
          · this computer is <span class="selectable font-mono">{{ status.selfIp ?? "—" }}</span> · {{ onlineCount }} of
          {{ status.peers.length }} other devices online
        </span>
      </p>
      <p v-if="!status.peers.length" class="mt-2 text-xs text-zinc-500">
        No other devices yet. Install Tailscale on your other computer and log in with the same account.
      </p>
      <ul v-else class="mt-3 divide-y divide-zinc-200 dark:divide-zinc-800">
        <li v-for="p in peers" :key="p.dnsName || p.name" class="flex items-center gap-3 py-2">
          <span class="size-2 shrink-0 rounded-full" :class="p.online ? 'bg-teal-400' : 'bg-zinc-400 dark:bg-zinc-600'" />
          <div class="min-w-0 flex-1">
            <p class="truncate text-sm font-medium" :class="p.online ? '' : 'text-zinc-500'">{{ p.name }}</p>
            <p class="font-mono text-xs text-zinc-500">
              {{ p.ip ?? "no IPv4 address" }} · {{ p.os || "unknown OS" }}{{ p.online ? "" : " · offline" }}
            </p>
          </div>
          <button
            v-if="p.online && p.ip"
            class="btn-secondary h-8 px-3 text-xs"
            :disabled="props.disabled"
            :aria-label="`Use ${p.name} (${p.ip})`"
            @click="emit('use', p.ip)"
          >
            Use
          </button>
        </li>
      </ul>
      <p class="mt-2 text-xs text-zinc-500">
        Connected must be running on the other computer. Entering its device ID also works: it is searched for on these
        devices too.
      </p>
    </template>

    <p v-else-if="status.state === 'error'" class="mt-3 text-sm text-amber-600 dark:text-amber-400">
      Couldn't read Tailscale's status: {{ status.message }}
    </p>
    <p v-else class="mt-3 text-sm text-zinc-600 dark:text-zinc-300">{{ hint[status.state] }}</p>
  </section>
</template>
