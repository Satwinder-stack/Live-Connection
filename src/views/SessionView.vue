<script setup lang="ts">
// Viewer window for one remote session: shows the remote screen and forwards input.
import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import { useRoute } from "vue-router";
import { Channel } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { ClipboardList, Keyboard, Maximize, Minimize, Monitor as MonitorIcon, MousePointer2, PhoneOff, Command, Upload, Volume2, VolumeX } from "lucide-vue-next";
import {
  api,
  errorMessage,
  type InputEvent,
  type MouseButtonName,
  type SessionInfo,
  type SessionStats,
  type TransferView,
  type Quality,
} from "../lib/ipc";
import TransferList from "../components/TransferList.vue";
import { formatElapsed } from "../lib/format";
import { toast } from "../lib/toast";
import { useNow } from "../lib/useNow";
import { VideoPlayer } from "../lib/videoPlayer";
import { isMac } from "../lib/platform";

const route = useRoute();
const id = Number(route.params.id);
const win = getCurrentWindow();

const info = ref<SessionInfo | null>(null);
const stats = ref<SessionStats | null>(null);
const ended = ref<string | null>(null);
const hasVideo = ref(false);
const videoSize = ref({ w: 0, h: 0 });
const fullscreen = ref(false);
const canvas = ref<HTMLCanvasElement | null>(null);
const now = useNow();

const canMouse = computed(() => !ended.value && !!info.value?.permissions.mouse);
const canKeyboard = computed(() => !ended.value && !!info.value?.permissions.keyboard);

let player: VideoPlayer | null = null;
const unlisten: UnlistenFn[] = [];

/** The monitor a switch was requested to, until the host confirms it (session-updated). */
const switchingTo = ref<string | null>(null);
let switchTimer: number | undefined;

async function chooseMonitor(monitorId: string) {
  if (!info.value || monitorId === info.value.monitor || switchingTo.value) return;
  switchingTo.value = monitorId;
  window.clearTimeout(switchTimer);
  // The host answers within a round trip; don't leave the buttons disabled if it never does.
  switchTimer = window.setTimeout(() => (switchingTo.value = null), 3000);
  try {
    await api.selectMonitor(id, monitorId);
  } catch (e) {
    switchingTo.value = null;
    toast(errorMessage(e), "error");
  }
}

/** Set while the connection is being restored after a network failure. */
const reconnecting = ref(false);
// The host says the window in front runs as administrator (input can't reach it). Shown once
// per such window, hides by itself.
const adminNotice = ref(false);
let adminNoticeTimer: number | undefined;
function showAdminNotice() {
  adminNotice.value = true;
  window.clearTimeout(adminNoticeTimer);
  adminNoticeTimer = window.setTimeout(() => (adminNotice.value = false), 15000);
}
const transfers = ref<TransferView[]>([]);
async function sendFiles() {
  try {
    await api.sendFiles(id);
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

const qualities: { value: Quality; label: string; title: string }[] = [
  { value: "speed", label: "Speed", title: "Lower resolution and bitrate, for slow connections" },
  { value: "balanced", label: "Balanced", title: "Full resolution at a normal bitrate" },
  { value: "sharp", label: "Sharp", title: "Twice the bitrate, for crisp text on fast connections" },
];
async function chooseQuality(q: Quality) {
  if (!info.value || info.value.quality === q) return;
  try {
    info.value = await api.setQuality(id, q);
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

async function sendCtrlAltDel() {
  try {
    await api.sendCtrlAltDel(id);
    toast("Ctrl+Alt+Del sent", "info");
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

async function toggleCmdAsCtrl() {
  if (!info.value || info.value.cmdAsCtrl === null) return;
  try {
    info.value = await api.setCmdAsCtrl(id, !info.value.cmdAsCtrl);
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

async function toggleSystemKeys() {
  if (!info.value) return;
  if (!info.value.systemKeysPermission) {
    // macOS: ask only now, on this click.
    try {
      info.value = await api.requestSystemKeysPermission(id);
      toast(
        info.value.systemKeysPermission
          ? "Allowed. Restart Connected if Cmd+Tab still stays on this Mac."
          : "Turn on Connected in System Settings → Privacy & Security → Input Monitoring, then restart Connected.",
        "info",
        8000,
      );
    } catch (e) {
      toast(errorMessage(e), "error");
    }
    return;
  }
  try {
    info.value = await api.setSystemKeys(id, !info.value.systemKeys);
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

async function toggleMute() {
  if (!info.value) return;
  try {
    info.value = await api.setAudioMuted(id, !info.value.audioMuted);
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

function send(event: InputEvent) {
  if (ended.value) return;
  api.sendInput(id, event).catch(() => {
    /* transient; the session status reports real failures */
  });
}

onMounted(async () => {
  info.value = await api.getSession(id).catch(() => null);
  if (!info.value) {
    ended.value = (await api.getSessionEndReason(id).catch(() => null)) ?? "This session has already ended.";
    return;
  }
  if (!VideoPlayer.supported()) {
    ended.value = "This computer cannot decode video (WebCodecs is unavailable in WebView2).";
    return;
  }
  player = new VideoPlayer(
    canvas.value!,
    () => api.requestKeyframe(id).catch(() => {}),
    (w, h) => {
      videoSize.value = { w, h };
      hasVideo.value = true;
    },
  );
  const channel = new Channel<ArrayBuffer>();
  channel.onmessage = (buf) => player?.push(buf);

  unlisten.push(
    await listen<SessionStats>("session-stats", (e) => {
      if (e.payload.id !== id) return;
      stats.value = e.payload;
      if (e.payload.fps > 0) reconnecting.value = false;
    }),
    await listen<{ id: number }>("session-reconnecting", (e) => {
      if (e.payload.id === id) reconnecting.value = true;
    }),
    await listen<SessionInfo>("session-updated", (e) => {
      if (e.payload.id !== id) return;
      info.value = e.payload;
      if (switchingTo.value && e.payload.monitor === switchingTo.value) switchingTo.value = null;
    }),
    await listen<TransferView>("transfer-progress", (e) => {
      const t = e.payload;
      if (t.sessionId !== id || t.direction !== "outgoing") return;
      const i = transfers.value.findIndex((x) => x.transferId === t.transferId);
      if (i >= 0) transfers.value.splice(i, 1, t);
      else transfers.value.push(t);
    }),
    await listen<{ id: number; notice: string }>("session-notice", (e) => {
      if (e.payload.id === id && e.payload.notice === "elevatedWindow") showAdminNotice();
    }),
    await listen<{ id: number; reason: string }>("session-ended", (e) => {
      if (e.payload.id === id) {
        ended.value = e.payload.reason;
        player?.close();
      }
    }),
  );
  try {
    await api.attachVideo(id, channel);
  } catch (e) {
    ended.value = errorMessage(e);
  }
  canvas.value?.focus();
});

onBeforeUnmount(() => {
  unlisten.forEach((u) => u());
  window.clearTimeout(adminNoticeTimer);
  player?.close();
});

// ---- input -----------------------------------------------------------------

/** Pointer position → 0..1 within the drawn video (the canvas uses object-fit: contain). */
function normalized(e: MouseEvent): { x: number; y: number } {
  const c = canvas.value!;
  const r = c.getBoundingClientRect();
  const { w, h } = videoSize.value;
  const scale = Math.min(r.width / w, r.height / h);
  const dw = w * scale;
  const dh = h * scale;
  const x = (e.clientX - r.left - (r.width - dw) / 2) / dw;
  const y = (e.clientY - r.top - (r.height - dh) / 2) / dh;
  return { x: Math.min(1, Math.max(0, x)), y: Math.min(1, Math.max(0, y)) };
}

const BUTTONS: MouseButtonName[] = ["left", "middle", "right", "back", "forward"];

let pendingMove: { x: number; y: number } | null = null;
let moveScheduled = false;
function onPointerMove(e: PointerEvent) {
  if (!canMouse.value || !hasVideo.value) return;
  pendingMove = normalized(e);
  if (!moveScheduled) {
    moveScheduled = true;
    requestAnimationFrame(() => {
      moveScheduled = false;
      if (pendingMove) send({ kind: "mouseMove", ...pendingMove });
      pendingMove = null;
    });
  }
}

function onPointerButton(e: PointerEvent, down: boolean) {
  canvas.value?.focus();
  if (!canMouse.value || !hasVideo.value) return;
  const button = BUTTONS[e.button];
  if (!button) return;
  e.preventDefault();
  if (down) canvas.value?.setPointerCapture(e.pointerId);
  send({ kind: "mouseButton", button, down, ...normalized(e) });
}

function onWheel(e: WheelEvent) {
  e.preventDefault();
  if (!canMouse.value) return;
  // Windows uses 120 per notch; Chromium reports ~100 px per notch in pixel mode.
  const unit = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 120 : 1.2;
  const dy = Math.round(-e.deltaY * unit);
  const dx = Math.round(e.deltaX * unit);
  if (dx || dy) send({ kind: "wheel", dx, dy });
}

function onKey(e: KeyboardEvent, down: boolean) {
  // Always swallow keys so the viewer window itself never reacts (F5 reload, etc.).
  e.preventDefault();
  e.stopPropagation();
  if (!canKeyboard.value || !e.code) return;
  send({ kind: "key", code: e.code, down });
}

function onBlur() {
  // Keys released while the window was unfocused would otherwise stay "held" remotely.
  if (!ended.value) send({ kind: "releaseAll" });
}

// ---- toolbar ---------------------------------------------------------------

async function toggleFullscreen() {
  fullscreen.value = !(await win.isFullscreen());
  await win.setFullscreen(fullscreen.value);
  canvas.value?.focus();
}

async function disconnect() {
  if (ended.value) {
    await win.close();
    return;
  }
  await api.endSession(id).catch(() => {});
}

const statusText = computed(() => {
  if (ended.value) return "Disconnected";
  if (reconnecting.value) return "Reconnecting…";
  if (!hasVideo.value) return "Waiting for video…";
  return "Connected";
});
</script>

<template>
  <div class="flex h-full flex-col bg-zinc-950 text-zinc-100">
    <!-- Toolbar -->
    <header class="flex h-11 shrink-0 items-center gap-3 border-b whitespace-nowrap border-zinc-800 bg-zinc-900 px-3 text-sm">
      <span class="size-2 rounded-full" :class="ended ? 'bg-red-500' : hasVideo ? 'bg-teal-400' : 'bg-amber-400'" />
      <div class="min-w-0 truncate" :title="info?.peerDeviceIdFormatted">
        <span class="font-medium">{{ info?.peerName ?? "Remote computer" }}</span>
        <span class="ml-2 hidden font-mono text-xs text-zinc-400 2xl:inline">{{ info?.peerDeviceIdFormatted }}</span>
      </div>
      <span class="text-xs text-zinc-400">{{ statusText }}</span>
      <span v-if="info && !ended" class="font-mono text-xs text-zinc-400" title="Session duration">
        {{ formatElapsed(info.startedAt, now) }}
      </span>
      <span v-if="stats && !ended" class="hidden font-mono text-xs text-zinc-500 xl:inline" title="Frames per second · bitrate · round-trip time">
        {{ stats.fps }} fps · {{ (stats.kbps / 1000).toFixed(1) }} Mbit/s · {{ stats.rttMs }} ms
      </span>

      <div class="ml-auto flex items-center gap-1">
        <div
          v-if="info && !ended && info.monitors.length > 1"
          class="mr-2 flex items-center gap-0.5 rounded-md bg-zinc-800 p-0.5"
          role="group"
          aria-label="Remote screen"
        >
          <button
            v-for="(m, i) in info.monitors"
            :key="m.id"
            class="flex h-7 items-center gap-1 rounded px-2 text-xs"
            :class="m.id === info.monitor ? 'bg-zinc-600 text-white' : 'text-zinc-400 hover:text-zinc-100'"
            :aria-pressed="m.id === info.monitor"
            :aria-label="`Screen ${i + 1}`"
            :title="`${m.name} · ${m.width}×${m.height}${m.primary ? ' · main screen' : ''}`"
            :disabled="switchingTo !== null"
            @click="chooseMonitor(m.id)"
          >
            <MonitorIcon class="size-3.5" /> {{ i + 1 }}
          </button>
        </div>
        <!-- What the other person allows, as compact icons (amber = turned off by them). -->
        <div v-if="info && !ended" class="mr-1 flex items-center gap-0.5 rounded-md bg-zinc-800/60 px-1 py-0.5" aria-label="Allowed by the other person" role="group">
          <span
            role="img"
            class="rounded p-1"
            :class="info.permissions.mouse ? 'text-zinc-300' : 'text-amber-400'"
            :aria-label="info.permissions.mouse ? 'Mouse' : 'Mouse off'"
            :title="info.permissions.mouse ? 'You can use the mouse' : 'The other person turned off mouse control'"
          >
            <MousePointer2 class="size-3.5" :class="!info.permissions.mouse && 'opacity-60'" />
          </span>
          <span
            role="img"
            class="rounded p-1"
            :class="info.permissions.keyboard ? 'text-zinc-300' : 'text-amber-400'"
            :aria-label="info.permissions.keyboard ? 'Keyboard' : 'Keyboard off'"
            :title="info.permissions.keyboard ? 'You can use the keyboard' : 'The other person turned off keyboard control'"
          >
            <Keyboard class="size-3.5" :class="!info.permissions.keyboard && 'opacity-60'" />
          </span>
          <span
            role="img"
            class="rounded p-1"
            :class="info.permissions.clipboard ? 'text-zinc-300' : 'text-zinc-600'"
            :aria-label="info.permissions.clipboard ? 'Clipboard' : 'Clipboard off'"
            :title="info.permissions.clipboard ? 'Copied text is shared both ways' : 'The clipboard is not shared'"
          >
            <ClipboardList class="size-3.5" />
          </span>
          <button
            v-if="info.permissions.keyboard"
            class="rounded p-1 hover:bg-zinc-700"
            :class="info.systemKeys && info.systemKeysPermission ? 'text-zinc-300' : 'text-zinc-600'"
            :aria-pressed="info.systemKeys && info.systemKeysPermission"
            :aria-label="!info.systemKeysPermission
              ? 'Allow sending system shortcuts'
              : info.systemKeys ? 'Keep system shortcuts on this computer' : 'Send system shortcuts to the other computer'"
            :title="!info.systemKeysPermission
              ? 'To send Cmd+Tab, Cmd+Space and similar keys, macOS needs Input Monitoring for Connected. Click to ask.'
              : isMac
              ? (info.systemKeys
                ? 'Cmd+Tab, Cmd+Space and similar keys go to the other computer while this window is focused. Click to keep them on this Mac.'
                : 'Cmd+Tab, Cmd+Space and similar keys stay on this Mac. Click to send them to the other computer.')
              : (info.systemKeys
                ? 'Win, Alt+Tab and similar keys go to the other computer while this window is focused (Ctrl+Alt+Del and Win+L always stay here). Click to keep them here.'
                : 'Win, Alt+Tab and similar keys stay on this computer. Click to send them to the other computer.')"
            @click="toggleSystemKeys"
          >
            <Command class="size-3.5" />
          </button>
          <button
            v-if="info.unattended && info.permissions.keyboard"
            class="rounded px-1 text-xs text-zinc-300 hover:bg-zinc-700"
            aria-label="Send Ctrl+Alt+Del"
            title="Press Ctrl+Alt+Del on the other computer (to unlock it or sign in). Needs its Connected service, with Ctrl+Alt+Del allowed by its administrator."
            @click="sendCtrlAltDel"
          >
            Ctrl+Alt+Del
          </button>
          <button
            v-if="info.permissions.keyboard && info.cmdAsCtrl !== null"
            class="rounded px-1 text-xs hover:bg-zinc-700"
            :class="info.cmdAsCtrl ? 'text-zinc-300' : 'text-zinc-600'"
            :aria-pressed="info.cmdAsCtrl"
            :aria-label="info.cmdAsCtrl ? 'Send Cmd as the Windows key' : 'Send Cmd as Ctrl'"
            :title="info.cmdAsCtrl
              ? 'Cmd works as Ctrl on the other computer (Cmd+C copies, Cmd+V pastes). Click to send Cmd as the Windows key.'
              : 'Cmd is sent as the Windows key. Click to make Cmd work as Ctrl.'"
            @click="toggleCmdAsCtrl"
          >
            ⌘→Ctrl
          </button>
          <button
            v-if="info.permissions.audio"
            class="rounded p-1 text-zinc-300 hover:bg-zinc-700"
            :aria-pressed="info.audioMuted"
            :aria-label="info.audioMuted ? 'Unmute sound' : 'Mute sound'"
            :title="info.audioMuted ? 'Sound muted here. Click to hear the other computer.' : 'Hearing the other computer. Click to mute.'"
            @click="toggleMute"
          >
            <VolumeX v-if="info.audioMuted" class="size-3.5 text-amber-400" />
            <Volume2 v-else class="size-3.5" />
          </button>
          <span v-else role="img" class="rounded p-1 text-zinc-600" aria-label="Sound off" title="The other person is not sharing sound">
            <VolumeX class="size-3.5" />
          </span>
        </div>
        <div v-if="info && !ended" class="flex rounded border border-zinc-700 text-xs" role="group" aria-label="Picture quality">
          <button
            v-for="q in qualities"
            :key="q.value"
            class="px-2 py-1 first:rounded-l last:rounded-r"
            :class="info.quality === q.value ? 'bg-zinc-700 text-zinc-100' : 'text-zinc-400 hover:bg-zinc-800'"
            :aria-pressed="info.quality === q.value"
            :title="q.title"
            @click="chooseQuality(q.value)"
          >
            {{ q.label }}
          </button>
        </div>
        <button
          v-if="info && !ended && info.permissions.files"
          class="flex items-center gap-1 rounded px-2 py-1 text-xs text-zinc-300 hover:bg-zinc-800"
          title="Choose files to send. They are saved in Downloads\Connected on the other computer."
          @click="sendFiles"
        >
          <Upload class="size-3.5" /> Send files
        </button>
        <button class="icon-btn !text-zinc-300 hover:!bg-zinc-800" :aria-label="fullscreen ? 'Exit full screen' : 'Full screen'" @click="toggleFullscreen">
          <Minimize v-if="fullscreen" class="size-4" />
          <Maximize v-else class="size-4" />
        </button>
        <button class="btn-danger ml-1 h-8 px-3 text-xs" @click="disconnect">
          <PhoneOff class="size-3.5" /> {{ ended ? "Close" : "Disconnect" }}
        </button>
      </div>
    </header>

    <!-- Remote screen -->
    <div class="relative min-h-0 flex-1">
      <canvas
        ref="canvas"
        tabindex="0"
        aria-label="Remote screen"
        class="h-full w-full object-contain outline-none"
        :class="canMouse ? 'cursor-default' : 'cursor-not-allowed'"
        @pointermove="onPointerMove"
        @pointerdown="onPointerButton($event, true)"
        @pointerup="onPointerButton($event, false)"
        @wheel="onWheel"
        @contextmenu.prevent
        @keydown="onKey($event, true)"
        @keyup="onKey($event, false)"
        @blur="onBlur"
      />
      <div v-if="!hasVideo && !ended" class="absolute inset-0 flex items-center justify-center text-sm text-zinc-400">
        Waiting for the remote screen…
      </div>
      <TransferList
        class="absolute right-3 bottom-3"
        :transfers="transfers"
        @dismiss="(tid) => (transfers = transfers.filter((t) => t.transferId !== tid))"
      />
      <div
        v-if="adminNotice && !ended && !reconnecting"
        class="absolute top-3 left-1/2 flex max-w-xl -translate-x-1/2 items-start gap-3 rounded-lg border border-amber-500/40 bg-zinc-900/95 px-4 py-3 text-sm shadow-lg"
        role="status"
      >
        <p class="text-zinc-200">
          This window runs as administrator, so your mouse and keyboard can't reach it. To control it, the other
          computer's owner turns on "Allow control of administrator windows" (needs the Connected service), or restarts
          Connected as administrator.
        </p>
        <button class="shrink-0 text-zinc-400 hover:text-zinc-100" aria-label="Dismiss" @click="adminNotice = false">✕</button>
      </div>
      <div
        v-if="reconnecting && !ended"
        class="absolute inset-0 flex flex-col items-center justify-center gap-2 bg-zinc-950/70 text-center"
        role="status"
      >
        <p class="text-lg font-medium">Connection lost</p>
        <p class="max-w-md text-sm text-zinc-400">Reconnecting… This can take up to a minute. Press Disconnect to stop.</p>
      </div>
      <div v-if="ended" class="absolute inset-0 flex flex-col items-center justify-center gap-4 bg-zinc-950/85 text-center">
        <p class="text-lg font-medium">Session ended</p>
        <p class="max-w-md text-sm text-zinc-400">{{ ended }}</p>
        <button class="btn-secondary" @click="win.close()">Close window</button>
      </div>
    </div>
  </div>
</template>
