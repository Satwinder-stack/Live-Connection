<script setup lang="ts">
// Always-on-top bar on the controlled computer: who is connected, what they may do, and a
// one-click way to end it. Shown by Rust for exactly as long as a host session exists.
import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { PhoneOff } from "lucide-vue-next";
import { api, errorMessage, type SessionInfo, type TransferView } from "../lib/ipc";
import { formatElapsed } from "../lib/format";
import { useNow } from "../lib/useNow";

const sessions = ref<SessionInfo[]>([]);
const hosts = computed(() => sessions.value.filter((s) => s.role === "host"));
const error = ref<string | null>(null);
const now = useNow();

async function refresh() {
  sessions.value = await api.listSessions().catch(() => sessions.value);
}

// Incoming transfers in progress, so the person here always sees files arriving.
const incoming = ref(new Map<string, TransferView>());
function receiving(sessionId: number): string | null {
  const list = [...incoming.value.values()].filter((t) => t.sessionId === sessionId);
  if (!list.length) return null;
  const done = list.reduce((a, t) => a + t.bytesDone, 0);
  const total = list.reduce((a, t) => a + t.totalBytes, 0);
  return total > 0 ? `${Math.floor((done / total) * 100)}%` : "…";
}

const unlisten: UnlistenFn[] = [];
onMounted(async () => {
  await refresh();
  unlisten.push(
    await listen("sessions-changed", refresh),
    await listen("session-updated", refresh),
    await listen<TransferView>("transfer-progress", (e) => {
      const t = e.payload;
      if (t.direction !== "incoming") return;
      const key = `${t.sessionId}:${t.transferId}`;
      const next = new Map(incoming.value);
      if (t.state === "running") next.set(key, t);
      else next.delete(key);
      incoming.value = next;
    }),
  );
});
onBeforeUnmount(() => unlisten.forEach((u) => u()));

async function toggle(s: SessionInfo, what: "mouse" | "keyboard" | "clipboard" | "audio" | "files") {
  error.value = null;
  try {
    const updated = await api.setSessionPermissions(s.id, { ...s.permissions, [what]: !s.permissions[what] });
    sessions.value = sessions.value.map((x) => (x.id === s.id ? updated : x));
  } catch (e) {
    error.value = errorMessage(e);
  }
}

async function disconnect(s: SessionInfo) {
  await api.endSession(s.id).catch((e) => (error.value = errorMessage(e)));
}
</script>

<template>
  <div class="flex h-full flex-col justify-center gap-1 bg-zinc-900 px-3 text-sm text-zinc-100 select-none" data-tauri-drag-region>
    <div v-for="s in hosts" :key="s.id" class="flex h-10 items-center gap-2.5" data-tauri-drag-region>
      <span class="relative flex size-2.5 shrink-0">
        <span class="absolute inline-flex size-full animate-ping rounded-full bg-red-500 opacity-60" />
        <span class="relative inline-flex size-2.5 rounded-full bg-red-500" />
      </span>
      <div class="min-w-0 flex-1 leading-tight" data-tauri-drag-region>
        <p class="truncate font-semibold" :title="s.peerName" data-tauri-drag-region>{{ s.peerName }}</p>
        <p class="truncate text-xs text-zinc-400" data-tauri-drag-region>
          <template v-if="s.unattended">Unattended ·</template>
          <template v-if="receiving(s.id)">Receiving files {{ receiving(s.id) }} ·</template>
          <template v-else>Controlling this PC ·</template>
          {{ formatElapsed(s.startedAt, now) }}
        </p>
      </div>
      <button
        class="flex h-7 items-center rounded px-2 text-xs"
        :class="s.permissions.mouse ? 'bg-zinc-700 text-zinc-100' : 'bg-zinc-800 text-zinc-500 line-through'"
        :aria-pressed="s.permissions.mouse"
        :aria-label="s.permissions.mouse ? 'Block mouse control' : 'Allow mouse control'"
        @click="toggle(s, 'mouse')"
      >
        Mouse
      </button>
      <button
        class="flex h-7 items-center rounded px-2 text-xs"
        :class="s.permissions.keyboard ? 'bg-zinc-700 text-zinc-100' : 'bg-zinc-800 text-zinc-500 line-through'"
        :aria-pressed="s.permissions.keyboard"
        :aria-label="s.permissions.keyboard ? 'Block keyboard control' : 'Allow keyboard control'"
        @click="toggle(s, 'keyboard')"
      >
        Keyboard
      </button>
      <button
        class="flex h-7 items-center rounded px-2 text-xs"
        :class="s.permissions.clipboard ? 'bg-zinc-700 text-zinc-100' : 'bg-zinc-800 text-zinc-500 line-through'"
        :aria-pressed="s.permissions.clipboard"
        :aria-label="s.permissions.clipboard ? 'Stop sharing the clipboard' : 'Share the clipboard'"
        title="Copied text is shared both ways"
        @click="toggle(s, 'clipboard')"
      >
        Clipboard
      </button>
      <button
        class="flex h-7 items-center rounded px-2 text-xs"
        :class="s.permissions.audio ? 'bg-zinc-700 text-zinc-100' : 'bg-zinc-800 text-zinc-500 line-through'"
        :aria-pressed="s.permissions.audio"
        :aria-label="s.permissions.audio ? 'Stop sharing sound' : 'Share sound'"
        title="What this computer's speakers play (never the microphone)"
        @click="toggle(s, 'audio')"
      >
        Sound
      </button>
      <button
        class="flex h-7 items-center rounded px-2 text-xs"
        :class="s.permissions.files ? 'bg-zinc-700 text-zinc-100' : 'bg-zinc-800 text-zinc-500 line-through'"
        :aria-pressed="s.permissions.files"
        :aria-label="s.permissions.files ? 'Stop receiving files' : 'Allow receiving files'"
        title="Files they send are saved in Downloads\Connected and never opened. Turning this off cancels transfers in progress."
        @click="toggle(s, 'files')"
      >
        Files
      </button>
      <button class="flex h-7 items-center gap-1 rounded bg-red-600 px-2.5 text-xs font-medium hover:bg-red-500" @click="disconnect(s)">
        <PhoneOff class="size-3.5" /> Disconnect
      </button>
    </div>
    <p v-if="error" class="truncate text-xs text-red-400">{{ error }}</p>
  </div>
</template>
