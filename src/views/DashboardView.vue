<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { useRoute, useRouter } from "vue-router";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  ArrowDownLeft,
  ArrowUpRight,
  Bookmark,
  Check,
  Copy,
  Loader2,
  Monitor,
  PhoneOff,
  Plug,
  ShieldAlert,
  Star,
  Trash2,
  Wifi,
  WifiOff,
  X,
} from "lucide-vue-next";
import {
  api,
  errorMessage,
  type HistoryEntry,
  type IdentityInfo,
  type NetworkStatus,
  type RemoteTargetCheck,
  type SessionInfo,
} from "../lib/ipc";
import { formatConnectInput, formatDuration, formatElapsed, formatRelative } from "../lib/format";
import { toast } from "../lib/toast";
import { useNow } from "../lib/useNow";
import { useDevicesStore } from "../stores/devices";
import TailnetCard from "../components/TailnetCard.vue";
import UpdateNotice from "../components/UpdateNotice.vue";

const route = useRoute();
const router = useRouter();
const devices = useDevicesStore();
const now = useNow();

const identity = ref<IdentityInfo | null>(null);
const status = ref<NetworkStatus | null>(null);
const history = ref<HistoryEntry[]>([]);
const sessions = ref<SessionInfo[]>([]);
const copied = ref(false);

const remoteInput = ref("");
const touched = ref(false);
const target = ref<RemoteTargetCheck | null>(null);
const idError = ref<string | null>(null);

const connecting = ref(false);
const stage = ref<string>("idle");
const connectError = ref<string | null>(null);
// Optional: the other computer's unattended access password (cleared after each attempt).
const usePassword = ref(false);
const password = ref("");
const keyChangedFor = ref<string | null>(null);

async function refreshSessions() {
  sessions.value = await api.listSessions().catch(() => sessions.value);
  history.value = await api.listHistory(8).catch(() => history.value);
}

const unlisten: UnlistenFn[] = [];
onMounted(async () => {
  try {
    const [i, s, h, ss] = await Promise.all([
      api.getIdentity(),
      api.getNetworkStatus(),
      api.listHistory(8),
      api.listSessions(),
      devices.load(),
    ]);
    identity.value = i;
    status.value = s;
    history.value = h;
    sessions.value = ss;
  } catch (e) {
    toast(errorMessage(e), "error");
  }
  unlisten.push(
    await listen("sessions-changed", refreshSessions),
    await listen<{ stage: string }>("connect-progress", (e) => (stage.value = e.payload.stage)),
  );
});
onBeforeUnmount(() => unlisten.forEach((u) => u()));

// Devices page "Use" links here as /?id=123456789.
watch(
  () => route.query.id,
  (q) => {
    if (typeof q === "string") {
      remoteInput.value = formatConnectInput(q);
      touched.value = true;
    }
  },
  { immediate: true },
);

let checkSeq = 0;
watch(remoteInput, async (value) => {
  const seq = ++checkSeq;
  connectError.value = null;
  keyChangedFor.value = null;
  if (!value.trim()) {
    target.value = null;
    idError.value = null;
    return;
  }
  try {
    const r = await api.validateRemoteId(value);
    if (seq === checkSeq) {
      target.value = r;
      idError.value = null;
    }
  } catch (e) {
    if (seq === checkSeq) {
      target.value = null;
      idError.value = errorMessage(e);
    }
  }
});

const isAddress = computed(() => /[.:\[]/.test(remoteInput.value));
const digitCount = computed(() => remoteInput.value.replace(/\D/g, "").length);
const showError = computed(() => !!idError.value && (touched.value || (!isAddress.value && digitCount.value >= 9)));
const savedMatch = computed(() =>
  target.value?.kind === "device" ? devices.byDeviceId(target.value.value) : undefined,
);

function onIdInput(e: Event) {
  const el = e.target as HTMLInputElement;
  const formatted = formatConnectInput(el.value);
  el.value = formatted;
  remoteInput.value = formatted;
}

function useDevice(formatted: string) {
  remoteInput.value = formatted;
  touched.value = true;
}

const stageText: Record<string, string> = {
  searching: "Looking for the device on your network and Tailscale…",
  connecting: "Connecting…",
  waiting: "Waiting for the other person to accept…",
  authenticating: "Checking the unattended access password…",
};

async function connect() {
  if (!target.value || connecting.value) return;
  connecting.value = true;
  connectError.value = null;
  keyChangedFor.value = null;
  stage.value = "connecting";
  try {
    const s = await api.connectRemote(target.value.value, usePassword.value ? password.value : undefined);
    toast(`Connected to ${s.peerName}.`, "success");
    remoteInput.value = "";
    touched.value = false;
  } catch (e) {
    const m = errorMessage(e);
    if (m.startsWith("KEY_CHANGED:")) {
      const [deviceId, text] = m.slice("KEY_CHANGED:".length).split(/\|(.*)/s);
      keyChangedFor.value = deviceId;
      connectError.value = text;
    } else if (m !== "Connection cancelled.") {
      connectError.value = m;
    }
  } finally {
    password.value = "";
    connecting.value = false;
    stage.value = "idle";
  }
}

async function trustNewKeyAndRetry() {
  if (!keyChangedFor.value) return;
  try {
    await api.forgetDeviceKey(keyChangedFor.value);
    await connect();
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

async function copyId() {
  if (!identity.value) return;
  try {
    await navigator.clipboard.writeText(identity.value.deviceIdFormatted);
    copied.value = true;
    setTimeout(() => (copied.value = false), 1500);
  } catch {
    toast("Could not copy to the clipboard.", "error");
  }
}

function saveDevice() {
  if (target.value?.kind === "device") router.push({ path: "/devices", query: { add: target.value.value } });
}

async function endSession(s: SessionInfo) {
  await api.endSession(s.id).catch((e) => toast(errorMessage(e), "error"));
}

async function removeHistory(id: number) {
  try {
    await api.removeHistoryEntry(id);
    history.value = history.value.filter((h) => h.id !== id);
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

async function clearHistory() {
  try {
    await api.clearHistory();
    history.value = [];
    toast("Connection history cleared.", "success");
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

function historyName(h: HistoryEntry) {
  return h.deviceName ?? devices.byDeviceId(h.deviceId)?.name ?? h.deviceIdFormatted;
}

const statusTone: Record<HistoryEntry["status"], string> = {
  active: "text-teal-500",
  ended: "text-zinc-500",
  rejected: "text-amber-500",
  failed: "text-red-500",
};
</script>

<template>
  <h1 class="sr-only">Home</h1>

  <UpdateNotice banner />

  <div class="grid gap-5 lg:grid-cols-5">
    <!-- This device -->
    <section class="card lg:col-span-2" aria-labelledby="this-device">
      <h2 id="this-device" class="card-title">This device</h2>
      <p class="mt-4 text-sm text-zinc-500 dark:text-zinc-400">Your device ID</p>
      <div class="mt-1 flex items-center gap-2">
        <span v-if="identity" id="own-device-id" class="selectable font-mono text-3xl font-semibold tracking-wide text-zinc-900 dark:text-white">{{
          identity.deviceIdFormatted
        }}</span>
        <span v-else class="h-9 w-48 animate-pulse rounded bg-zinc-200 dark:bg-zinc-800" />
        <button class="icon-btn" :aria-label="copied ? 'Copied' : 'Copy device ID'" :disabled="!identity" @click="copyId">
          <Check v-if="copied" class="size-4 text-teal-500" />
          <Copy v-else class="size-4" />
        </button>
      </div>
      <p class="mt-1 text-xs text-zinc-500">Share this ID with someone who should connect to this computer.</p>

      <div class="mt-5 flex items-start gap-2.5 rounded-lg bg-zinc-100 px-3 py-2.5 dark:bg-zinc-800/60">
        <template v-if="status?.lan?.acceptingRequests">
          <Wifi class="mt-0.5 size-4 shrink-0 text-teal-500" />
          <div class="text-sm">
            <p class="font-medium">Ready for connections</p>
            <p class="text-xs text-zinc-500 dark:text-zinc-400">
              Reachable on your network (UDP port {{ status.lan.port }}). Requests always need your approval.
            </p>
          </div>
        </template>
        <template v-else-if="status?.lan">
          <WifiOff class="mt-0.5 size-4 shrink-0 text-amber-500" />
          <div class="text-sm">
            <p class="font-medium">Not accepting requests</p>
            <p class="text-xs text-zinc-500 dark:text-zinc-400">
              You can still connect to others.
              <RouterLink to="/settings" class="text-teal-600 hover:underline dark:text-teal-400">Change</RouterLink>
            </p>
          </div>
        </template>
        <template v-else-if="status">
          <WifiOff class="mt-0.5 size-4 shrink-0 text-red-500" />
          <div class="text-sm">
            <p class="font-medium">Network unavailable</p>
            <p class="text-xs text-zinc-500 dark:text-zinc-400">Connected could not open its network port. See the log for details.</p>
          </div>
        </template>
        <p v-else class="text-sm text-zinc-500">Checking…</p>
      </div>
    </section>

    <!-- Connect -->
    <section class="card lg:col-span-3" aria-labelledby="connect">
      <h2 id="connect" class="card-title">Connect to a remote device</h2>
      <form class="mt-4" @submit.prevent="connect">
        <label for="remote-id" class="text-sm text-zinc-500 dark:text-zinc-400">Remote device ID or IP address</label>
        <div class="mt-1 flex gap-2">
          <div class="relative flex-1">
            <input
              id="remote-id"
              :value="remoteInput"
              class="field h-11 pr-9 font-mono text-lg tracking-wide"
              :class="showError ? '!border-red-500 focus:!ring-red-500/30' : ''"
              placeholder="000 000 000"
              autocomplete="off"
              spellcheck="false"
              :disabled="connecting"
              :aria-invalid="showError"
              aria-describedby="remote-id-help"
              @input="onIdInput"
              @blur="touched = remoteInput.length > 0"
            />
            <button
              v-if="remoteInput && !connecting"
              type="button"
              class="absolute top-1/2 right-2 -translate-y-1/2 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200"
              aria-label="Clear"
              @click="(remoteInput = ''), (touched = false)"
            >
              <X class="size-4" />
            </button>
          </div>
          <button v-if="!connecting" type="submit" class="btn-primary h-11 px-6" :disabled="!target">
            <Plug class="size-4" /> Connect
          </button>
          <button v-else type="button" class="btn-secondary h-11 px-5" @click="api.cancelConnect()">Cancel</button>
        </div>
        <div class="mt-2">
          <button
            v-if="!usePassword"
            type="button"
            class="text-xs text-zinc-500 underline-offset-2 hover:underline"
            :disabled="connecting"
            @click="usePassword = true"
          >
            Connect with an unattended access password
          </button>
          <div v-else class="flex items-center gap-2">
            <input
              v-model="password"
              type="password"
              class="field h-9 max-w-xs"
              placeholder="Unattended access password"
              autocomplete="off"
              aria-label="Unattended access password of the other computer"
              :disabled="connecting"
            />
            <button type="button" class="text-xs text-zinc-500 hover:underline" :disabled="connecting" @click="(usePassword = false), (password = '')">
              Ask for approval instead
            </button>
          </div>
        </div>
        <p id="remote-id-help" class="mt-2 min-h-5 text-sm" aria-live="polite">
          <span v-if="connecting" class="flex items-center gap-2 text-zinc-600 dark:text-zinc-300">
            <Loader2 class="size-4 animate-spin" /> {{ stageText[stage] ?? "Connecting…" }}
          </span>
          <span v-else-if="showError" class="text-red-500">{{ idError }}</span>
          <span v-else-if="savedMatch" class="text-zinc-600 dark:text-zinc-300">
            <Bookmark class="-mt-0.5 inline size-3.5 text-teal-500" /> {{ savedMatch.name }}
          </span>
          <span v-else-if="target?.kind === 'device'" class="text-zinc-500">
            Valid ID.
            <button type="button" class="text-teal-600 hover:underline dark:text-teal-400" @click="saveDevice">Save this device</button>
          </span>
          <span v-else-if="target?.kind === 'address'" class="text-zinc-500">Connect directly to {{ target.formatted }}</span>
        </p>
      </form>

      <div v-if="connectError" class="mt-2 flex gap-2 rounded-lg bg-red-500/10 p-3 text-sm text-red-700 dark:text-red-300" role="alert">
        <ShieldAlert v-if="keyChangedFor" class="mt-0.5 size-4 shrink-0" />
        <div>
          <p>{{ connectError }}</p>
          <button v-if="keyChangedFor" class="btn-secondary mt-2 h-8 px-3 text-xs" @click="trustNewKeyAndRetry">
            I trust this device — use its new key
          </button>
        </div>
      </div>
      <p v-else class="mt-1 text-xs text-zinc-500">
        Enter a device ID to find it on your network or Tailscale, or enter an IP address to connect directly.
      </p>

      <div v-if="devices.favorites.length" class="mt-5">
        <h3 class="text-sm text-zinc-500 dark:text-zinc-400">Favorites</h3>
        <div class="mt-2 flex flex-wrap gap-2">
          <button
            v-for="d in devices.favorites"
            :key="d.id"
            type="button"
            class="flex items-center gap-2 rounded-lg border border-zinc-200 px-3 py-1.5 text-sm hover:border-teal-500 hover:bg-teal-500/5 dark:border-zinc-700"
            :title="`Use ${d.deviceIdFormatted}`"
            :disabled="connecting"
            @click="useDevice(d.deviceIdFormatted)"
          >
            <Star class="size-3.5 fill-amber-400 text-amber-400" />
            {{ d.name }}
          </button>
        </div>
      </div>
    </section>
  </div>

  <TailnetCard :disabled="connecting" @use="useDevice" />

  <!-- Active sessions -->
  <section v-if="sessions.length" class="card mt-5" aria-labelledby="active">
    <h2 id="active" class="card-title">Active sessions</h2>
    <ul class="mt-3 divide-y divide-zinc-200 dark:divide-zinc-800">
      <li v-for="s in sessions" :key="s.id" class="flex items-center gap-3 py-2.5">
        <span class="size-2 rounded-full" :class="s.role === 'host' ? 'bg-red-500' : 'bg-teal-400'" />
        <div class="min-w-0 flex-1">
          <p class="truncate text-sm font-medium">
            {{ s.role === "host" ? `${s.peerName} is controlling this computer` : `You are controlling ${s.peerName}` }}
          </p>
          <p class="font-mono text-xs text-zinc-500">{{ s.peerDeviceIdFormatted }} · {{ s.address }}</p>
        </div>
        <span class="font-mono text-xs text-zinc-500">{{ formatElapsed(s.startedAt, now) }}</span>
        <button v-if="s.role === 'controller'" class="btn-secondary h-8 px-3 text-xs" @click="api.focusSession(s.id)">Show</button>
        <button class="btn-danger h-8 px-3 text-xs" @click="endSession(s)"><PhoneOff class="size-3.5" /> Disconnect</button>
      </li>
    </ul>
  </section>

  <!-- Recent connections -->
  <section class="card mt-5" aria-labelledby="recent">
    <div class="flex items-center justify-between">
      <h2 id="recent" class="card-title">Recent connections</h2>
      <button v-if="history.length" class="btn-ghost text-xs" @click="clearHistory">
        <Trash2 class="size-3.5" /> Clear history
      </button>
    </div>

    <div v-if="!history.length" class="flex flex-col items-center py-10 text-center">
      <Monitor class="size-8 text-zinc-300 dark:text-zinc-700" />
      <p class="mt-3 text-sm font-medium">No connections yet</p>
      <p class="mt-1 max-w-sm text-xs text-zinc-500">
        Sessions you start or accept will be listed here, with when they happened and how long they lasted.
      </p>
    </div>

    <ul v-else class="mt-3 divide-y divide-zinc-200 dark:divide-zinc-800">
      <li v-for="h in history" :key="h.id" class="group flex items-center gap-3 py-2.5">
        <ArrowUpRight v-if="h.direction === 'outgoing'" class="size-4 text-zinc-400" aria-label="Outgoing" />
        <ArrowDownLeft v-else class="size-4 text-zinc-400" aria-label="Incoming" />
        <div class="min-w-0 flex-1">
          <p class="truncate text-sm font-medium">{{ historyName(h) }}</p>
          <p class="font-mono text-xs text-zinc-500">{{ h.deviceIdFormatted }}</p>
        </div>
        <span class="text-xs capitalize" :class="statusTone[h.status]">{{ h.status }}</span>
        <span class="w-20 text-right text-xs text-zinc-500">{{ h.durationSecs != null ? formatDuration(h.durationSecs) : "—" }}</span>
        <span class="w-28 text-right text-xs text-zinc-500">{{ formatRelative(h.startedAt) }}</span>
        <button class="icon-btn opacity-0 group-hover:opacity-100 focus:opacity-100" aria-label="Remove from history" @click="removeHistory(h.id)">
          <X class="size-4" />
        </button>
      </li>
    </ul>
  </section>
</template>
