<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { api } from "../lib/ipc";
import { formatDateTime } from "../lib/format";
import { toast } from "../lib/toast";
import { updateStatus, watchUpdates } from "../lib/updates";

/** `banner`: only shown when an update is available (Home). Otherwise the full About row. */
const props = defineProps<{ banner?: boolean }>();

const status = updateStatus;
const working = ref(false);

onMounted(watchUpdates);

const visible = computed(() => {
  const s = status.value;
  if (!s?.configured) return false;
  return props.banner ? !!s.available : true;
});

async function check() {
  working.value = true;
  try {
    const s = await api.checkForUpdate();
    status.value = s;
    if (!s.available) toast("Connected is up to date", "success");
  } catch (e) {
    toast(String(e), "error");
  } finally {
    working.value = false;
  }
}

async function install() {
  working.value = true;
  try {
    // On success the installer closes and restarts Connected.
    await api.installUpdate();
  } catch (e) {
    toast(String(e), "error");
  } finally {
    working.value = false;
  }
}
</script>

<template>
  <template v-if="visible && status">
    <section v-if="banner" class="card mb-5 flex flex-wrap items-center gap-3" aria-label="Update available" role="status">
      <p class="flex-1 text-sm">
        <span class="font-medium">Update {{ status.available }} available.</span>
        <span class="text-zinc-500"> It installs only when you click Install, and Connected restarts.</span>
      </p>
      <span v-if="status.installing !== null" class="text-sm text-zinc-500">Downloading {{ status.installing }}%…</span>
      <button v-else class="btn-primary" :disabled="working" @click="install">Install update</button>
    </section>

    <template v-else>
      <dt class="text-zinc-500">Updates</dt>
      <dd class="flex flex-wrap items-center gap-3">
        <span v-if="status.installing !== null">Downloading {{ status.installing }}%…</span>
        <span v-else-if="status.checking">Checking…</span>
        <span v-else-if="status.available">Update {{ status.available }} available</span>
        <span v-else-if="status.error" class="text-red-600 dark:text-red-400">{{ status.error }}</span>
        <span v-else-if="status.lastChecked" class="text-zinc-500">Up to date (checked {{ formatDateTime(status.lastChecked * 1000) }})</span>
        <span v-else class="text-zinc-500">Not checked yet</span>

        <button
          v-if="status.available && status.installing === null"
          class="btn-primary"
          :disabled="working"
          @click="install"
        >
          Install update
        </button>
        <button
          v-if="status.installing === null"
          class="btn-secondary"
          :disabled="working || status.checking"
          @click="check"
        >
          Check for updates
        </button>
      </dd>
    </template>
  </template>
</template>
