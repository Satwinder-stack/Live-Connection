<script setup lang="ts">
// File transfers of one session, with progress and a cancel button. Finished entries can be
// dismissed; they are only kept in this window.
import { CheckCircle2, Download, Upload, X, XCircle } from "lucide-vue-next";
import { api, errorMessage, type TransferView } from "../lib/ipc";
import { formatBytes } from "../lib/format";
import { toast } from "../lib/toast";

defineProps<{ transfers: TransferView[] }>();
const emit = defineEmits<{ dismiss: [transferId: number] }>();

function percent(t: TransferView) {
  return t.totalBytes > 0 ? Math.floor((t.bytesDone / t.totalBytes) * 100) : t.state === "done" ? 100 : 0;
}

async function cancel(t: TransferView) {
  await api.cancelTransfer(t.sessionId, t.transferId).catch((e) => toast(errorMessage(e), "error"));
}
</script>

<template>
  <ul v-if="transfers.length" class="w-80 space-y-2" aria-label="File transfers">
    <li
      v-for="t in transfers"
      :key="t.transferId"
      class="rounded-lg border border-zinc-700 bg-zinc-900/95 p-3 text-xs text-zinc-200 shadow-lg"
    >
      <div class="flex items-center gap-2">
        <Upload v-if="t.direction === 'outgoing'" class="size-4 shrink-0 text-zinc-400" />
        <Download v-else class="size-4 shrink-0 text-zinc-400" />
        <p class="min-w-0 flex-1 truncate font-medium" :title="t.label">{{ t.label }}</p>
        <button
          v-if="t.state === 'running'"
          class="rounded p-0.5 hover:bg-zinc-700"
          :aria-label="`Cancel sending ${t.label}`"
          @click="cancel(t)"
        >
          <X class="size-3.5" />
        </button>
        <button v-else class="rounded p-0.5 hover:bg-zinc-700" :aria-label="`Dismiss ${t.label}`" @click="emit('dismiss', t.transferId)">
          <X class="size-3.5" />
        </button>
      </div>
      <div v-if="t.state === 'running'" class="mt-2">
        <div class="h-1.5 overflow-hidden rounded bg-zinc-700" role="progressbar" :aria-valuenow="percent(t)" aria-valuemin="0" aria-valuemax="100">
          <div class="h-full bg-teal-500 transition-[width]" :style="{ width: percent(t) + '%' }" />
        </div>
        <p class="mt-1 text-zinc-400">
          {{ formatBytes(t.bytesDone) }} of {{ formatBytes(t.totalBytes) }} · file {{ Math.min(t.filesDone + 1, t.totalFiles) }} of {{ t.totalFiles }}
        </p>
      </div>
      <p v-else-if="t.state === 'done'" class="mt-1 flex items-center gap-1 text-teal-400">
        <CheckCircle2 class="size-3.5" /> {{ t.direction === "outgoing" ? "Sent" : "Saved" }} {{ t.totalFiles }} file{{ t.totalFiles === 1 ? "" : "s" }} ({{ formatBytes(t.totalBytes) }})
      </p>
      <p v-else class="mt-1 flex items-center gap-1" :class="t.state === 'cancelled' ? 'text-zinc-400' : 'text-red-400'">
        <XCircle class="size-3.5" /> {{ t.message ?? (t.state === "cancelled" ? "Cancelled" : "Failed") }}
      </p>
    </li>
  </ul>
</template>
