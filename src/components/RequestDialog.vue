<script setup lang="ts">
// Incoming connection requests. Nothing is shared until the user presses Accept here.
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { ClipboardList, FolderDown, Keyboard, Monitor, Volume2, MousePointer2, ShieldAlert, ShieldCheck } from "lucide-vue-next";
import { api, errorMessage, type RequestInfo } from "../lib/ipc";
import { toast } from "../lib/toast";
import { useNow } from "../lib/useNow";

const requests = ref<RequestInfo[]>([]);
const current = computed(() => requests.value[0] ?? null);
const perms = reactive({ mouse: true, keyboard: true, clipboard: true, audio: true, files: true });
const busy = ref(false);
const trust = ref(false);
const now = useNow(500);
const secondsLeft = computed(() =>
  current.value ? Math.max(0, Math.ceil((current.value.expiresAt - now.value) / 1000)) : 0,
);

// Every new request starts from the defaults. Control is pre-ticked only for a device whose
// key we already know; a new or changed key starts view-only.
// The buttons stay disabled briefly whenever the shown request changes, so a click meant for
// one request can't land on another that slid into its place (e.g. when the first is withdrawn).
const armed = ref(false);
let armTimer: number | undefined;
watch(
  () => current.value?.id,
  () => {
    const r = current.value;
    const known = r?.keyStatus === "known";
    perms.mouse = known;
    perms.keyboard = known;
    perms.clipboard = known;
    perms.audio = known;
    perms.files = known;
    // Never pre-ticked: trusting a device is a deliberate choice.
    trust.value = false;
    armed.value = false;
    window.clearTimeout(armTimer);
    armTimer = window.setTimeout(() => (armed.value = true), 1500);
  },
  { immediate: true },
);

const unlisten: UnlistenFn[] = [];
onMounted(async () => {
  requests.value = await api.listRequests().catch(() => []);
  unlisten.push(
    await listen<RequestInfo>("incoming-request", (e) => {
      if (!requests.value.some((r) => r.id === e.payload.id)) requests.value.push(e.payload);
    }),
    await listen<number>("request-closed", (e) => {
      requests.value = requests.value.filter((r) => r.id !== e.payload);
    }),
  );
});
onBeforeUnmount(() => unlisten.forEach((u) => u()));

/** `requestId` is the request the dialog was showing when the button was rendered. */
async function respond(requestId: number, accept: boolean) {
  const r = current.value;
  if (!r || r.id !== requestId || !armed.value) return;
  busy.value = true;
  try {
    await api.respondRequest(r.id, accept, {
      view: true,
      mouse: perms.mouse,
      keyboard: perms.keyboard,
      clipboard: perms.clipboard,
      audio: perms.audio,
      files: perms.files,
    }, accept && trust.value);
    if (accept) toast(`${r.savedName ?? r.deviceName} is now connected.`, "success");
  } catch (e) {
    toast(errorMessage(e), "error");
  } finally {
    requests.value = requests.value.filter((x) => x.id !== r.id);
    busy.value = false;
  }
}
</script>

<template>
  <div
    v-if="current"
    class="fixed inset-0 z-40 flex items-center justify-center bg-black/60 p-6"
    role="dialog"
    aria-modal="true"
    aria-labelledby="req-title"
  >
    <div class="w-full max-w-md rounded-2xl border border-zinc-200 bg-white p-6 shadow-2xl dark:border-zinc-700 dark:bg-zinc-900">
      <p class="text-xs font-semibold tracking-wider text-teal-600 uppercase dark:text-teal-400">Incoming connection</p>
      <h2 id="req-title" class="mt-2 text-lg font-semibold">
        <template v-if="current.savedName">{{ current.savedName }} wants to connect to this computer</template>
        <template v-else>A computer calling itself “{{ current.deviceName }}” wants to connect</template>
      </h2>

      <dl class="mt-4 grid grid-cols-[7rem_1fr] gap-y-1.5 text-sm">
        <dt class="text-zinc-500">Device ID</dt>
        <dd class="font-mono">{{ current.deviceIdFormatted }}</dd>
        <dt class="text-zinc-500">Computer</dt>
        <dd>{{ current.deviceName }}</dd>
        <dt class="text-zinc-500">Address</dt>
        <dd class="font-mono">{{ current.address }}</dd>
        <dt class="text-zinc-500">Key</dt>
        <dd class="font-mono text-xs leading-5">{{ current.fingerprint }}</dd>
      </dl>

      <p
        v-if="current.keyStatus === 'changed'"
        class="mt-4 flex gap-2 rounded-lg bg-red-500/10 p-3 text-sm text-red-700 dark:text-red-300"
        role="alert"
      >
        <ShieldAlert class="mt-0.5 size-4 shrink-0" />
        <span>
          <strong>This device's identity key has changed</strong> since your last session. Only accept if you know why
          (for example, Connected was reinstalled on it). Control is off by default.
        </span>
      </p>
      <p v-else-if="current.keyStatus === 'known'" class="mt-4 flex gap-2 text-sm text-zinc-600 dark:text-zinc-400">
        <ShieldCheck class="mt-0.5 size-4 shrink-0 text-teal-500" /> You have connected with this device before.
      </p>
      <p v-else class="mt-4 text-sm text-zinc-600 dark:text-zinc-400">
        This is the first connection from this device. Its name and ID are not verified yet. Only accept if you know
        who it is. Control is off by default.
      </p>

      <fieldset class="mt-4 space-y-2 rounded-lg border border-zinc-200 p-3 text-sm dark:border-zinc-700">
        <legend class="px-1 text-xs text-zinc-500">Allow them to</legend>
        <label class="flex items-center gap-2 text-zinc-500">
          <input type="checkbox" checked disabled class="size-4 accent-teal-600" />
          <Monitor class="size-4" /> See your screen
        </label>
        <label class="flex cursor-pointer items-center gap-2">
          <input v-model="perms.mouse" type="checkbox" class="size-4 accent-teal-600" />
          <MousePointer2 class="size-4" /> Control the mouse
        </label>
        <label class="flex cursor-pointer items-center gap-2">
          <input v-model="perms.keyboard" type="checkbox" class="size-4 accent-teal-600" />
          <Keyboard class="size-4" /> Use the keyboard
        </label>
        <label class="flex cursor-pointer items-center gap-2">
          <input v-model="perms.clipboard" type="checkbox" class="size-4 accent-teal-600" />
          <ClipboardList class="size-4" /> Share the clipboard (copied text, both ways)
        </label>
        <label class="flex cursor-pointer items-center gap-2">
          <input v-model="perms.audio" type="checkbox" class="size-4 accent-teal-600" />
          <Volume2 class="size-4" /> Hear this computer's sound (not the microphone)
        </label>
        <label class="flex cursor-pointer items-center gap-2">
          <input v-model="perms.files" type="checkbox" class="size-4 accent-teal-600" />
          <FolderDown class="size-4" /> Send you files (saved in Downloads\Connected, never opened)
        </label>
      </fieldset>
      <label
        v-if="current.canTrust && !current.trusted"
        class="mt-3 flex cursor-pointer items-start gap-2 rounded-lg border border-amber-300/60 p-3 text-sm dark:border-amber-500/30"
      >
        <input v-model="trust" type="checkbox" class="mt-0.5 size-4 accent-amber-600" />
        <span>
          Trust this device for unattended access
          <span class="block text-xs text-zinc-500">
            With your unattended password it can then connect without anyone accepting. Only for your own computers.
          </span>
        </span>
      </label>
      <p v-else-if="current.trusted" class="mt-3 text-xs text-zinc-500">This device is trusted for unattended access.</p>

      <div class="mt-5 flex items-center gap-2">
        <button class="btn-primary flex-1" :disabled="busy || !armed" @click="respond(current.id, true)">Accept</button>
        <button class="btn-secondary flex-1" :disabled="busy || !armed" @click="respond(current.id, false)">Decline</button>
      </div>
      <p class="mt-3 text-center text-xs text-zinc-500">
        Declines automatically in {{ secondsLeft }} s<span v-if="requests.length > 1"> · {{ requests.length - 1 }} more waiting</span>
      </p>
    </div>
  </div>
</template>
