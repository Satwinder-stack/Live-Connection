<script setup lang="ts">
import { onMounted, ref } from "vue";
import { api, errorMessage, type HostPermissions } from "../lib/ipc";
import { toast } from "../lib/toast";

const perms = ref<HostPermissions | null>(null);
const busy = ref(false);

onMounted(async () => {
  perms.value = await api.getHostPermissions();
});

// macOS shows its own prompt, or (if it was refused before) nothing: then the owner has to
// switch it on in System Settings, and usually restart Connected.
async function allow(kind: "screen" | "input") {
  busy.value = true;
  try {
    perms.value = await api.requestHostPermission(kind);
    const ok = kind === "screen" ? perms.value.screen : perms.value.input;
    if (!ok) {
      const pane = kind === "screen" ? "Screen & System Audio Recording" : "Accessibility";
      toast(`Turn on Connected in System Settings → Privacy & Security → ${pane}, then restart Connected.`, "info", 9000);
    }
  } catch (e) {
    toast(errorMessage(e), "error");
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <section class="card" aria-labelledby="mac-host">
    <h2 id="mac-host" class="card-title">Being controlled (macOS permissions)</h2>
    <p class="mt-1 text-sm text-zinc-500">
      Others can only see or control this Mac after you allow it here, and after you accept each request.
    </p>
    <dl v-if="perms" class="mt-4 grid grid-cols-[12rem_1fr] items-center gap-x-4 gap-y-3 text-sm">
      <dt class="text-zinc-500">Screen Recording</dt>
      <dd class="flex items-center gap-3">
        <span>{{ perms.screen ? "Allowed" : "Not allowed: requests to connect are declined" }}</span>
        <button v-if="!perms.screen" class="btn-secondary" :disabled="busy" @click="allow('screen')">
          Allow Screen Recording
        </button>
      </dd>
      <dt class="text-zinc-500">Accessibility</dt>
      <dd class="flex items-center gap-3">
        <span>{{ perms.input ? "Allowed" : "Not allowed: others can watch but not control" }}</span>
        <button v-if="!perms.input" class="btn-secondary" :disabled="busy" @click="allow('input')">
          Allow Accessibility
        </button>
      </dd>
    </dl>
  </section>
</template>
