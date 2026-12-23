<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from "vue";
import { useRoute, useRouter } from "vue-router";
import { ArrowRight, Check, Monitor, Pencil, Plus, Search, Star, Trash2, X } from "lucide-vue-next";
import { errorMessage, type SavedDevice } from "../lib/ipc";
import { formatDate, formatIdInput } from "../lib/format";
import { toast } from "../lib/toast";
import { useDevicesStore } from "../stores/devices";

const route = useRoute();
const router = useRouter();
const devices = useDevicesStore();

const query = ref("");
const filtered = computed(() => {
  const q = query.value.trim().toLowerCase();
  const qDigits = q.replace(/\D/g, "");
  if (!q) return devices.items;
  return devices.items.filter(
    (d) => d.name.toLowerCase().includes(q) || (qDigits.length > 0 && d.deviceId.includes(qDigits)),
  );
});

onMounted(() => devices.load().catch((e) => toast(errorMessage(e), "error")));

// ---- Add ---------------------------------------------------------------
const adding = ref(false);
const newId = ref("");
const newName = ref("");
const newFavorite = ref(false);
const addError = ref<string | null>(null);
const busy = ref(false);
const nameInput = ref<HTMLInputElement | null>(null);
const idInput = ref<HTMLInputElement | null>(null);

function openAdd(prefillId?: string) {
  adding.value = true;
  addError.value = null;
  newId.value = prefillId ? formatIdInput(prefillId) : "";
  newName.value = "";
  newFavorite.value = false;
  nextTick(() => (prefillId ? nameInput.value : idInput.value)?.focus());
}

// Dashboard "Save this device" links here as /devices?add=123456789.
watch(
  () => route.query.add,
  (q) => {
    if (typeof q === "string") {
      openAdd(q);
      router.replace({ query: {} });
    }
  },
  { immediate: true },
);

async function submitAdd() {
  busy.value = true;
  addError.value = null;
  try {
    const d = await devices.add(newId.value, newName.value, newFavorite.value);
    toast(`Saved ${d.name}.`, "success");
    adding.value = false;
  } catch (e) {
    addError.value = errorMessage(e);
  } finally {
    busy.value = false;
  }
}

// ---- Rename ------------------------------------------------------------
const editingId = ref<number | null>(null);
const editName = ref("");

function startRename(d: SavedDevice) {
  editingId.value = d.id;
  editName.value = d.name;
  nextTick(() => document.getElementById(`rename-${d.id}`)?.focus());
}

async function submitRename(d: SavedDevice) {
  if (editName.value.trim() === d.name) {
    editingId.value = null;
    return;
  }
  try {
    await devices.rename(d.id, editName.value);
    editingId.value = null;
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

// ---- Favorite / remove -------------------------------------------------
async function toggleFavorite(d: SavedDevice) {
  try {
    await devices.setFavorite(d.id, !d.favorite);
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

const confirmingRemove = ref<number | null>(null);

async function remove(d: SavedDevice) {
  try {
    await devices.remove(d.id);
    confirmingRemove.value = null;
    toast(`Removed ${d.name}.`, "success");
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

function useOnDashboard(d: SavedDevice) {
  router.push({ path: "/", query: { id: d.deviceId } });
}

// The remote ID input formats as you type.
function onNewIdInput(e: Event) {
  const el = e.target as HTMLInputElement;
  el.value = formatIdInput(el.value);
  newId.value = el.value;
}
</script>

<template>
  <div class="flex items-center justify-between">
    <div>
      <h1 class="text-2xl font-semibold tracking-tight" style="font-family: var(--font-display)">Devices</h1>
      <p class="mt-1 text-sm text-zinc-500">Computers you connect to often. Favorites also appear on the Home page.</p>
    </div>
    <button v-if="!adding" class="btn-primary" @click="openAdd()"><Plus class="size-4" /> Add device</button>
  </div>

  <!-- Add form -->
  <form v-if="adding" class="card mt-5" @submit.prevent="submitAdd">
    <h2 class="card-title">Add a device</h2>
    <div class="mt-4 grid gap-4 sm:grid-cols-2">
      <div>
        <label for="new-id" class="text-sm text-zinc-500 dark:text-zinc-400">Device ID</label>
        <input
          id="new-id"
          ref="idInput"
          :value="newId"
          class="field mt-1 font-mono tracking-wide"
          placeholder="000 000 000"
          inputmode="numeric"
          autocomplete="off"
          required
          @input="onNewIdInput"
        />
      </div>
      <div>
        <label for="new-name" class="text-sm text-zinc-500 dark:text-zinc-400">Name</label>
        <input
          id="new-name"
          ref="nameInput"
          v-model="newName"
          class="field mt-1"
          placeholder="e.g. Office PC"
          maxlength="64"
          required
        />
      </div>
    </div>
    <label class="mt-4 inline-flex cursor-pointer items-center gap-2 text-sm">
      <input v-model="newFavorite" type="checkbox" class="size-4 accent-teal-600" />
      Add to favorites
    </label>
    <p v-if="addError" class="mt-3 text-sm text-red-500" role="alert">{{ addError }}</p>
    <div class="mt-4 flex gap-2">
      <button type="submit" class="btn-primary" :disabled="busy">Save device</button>
      <button type="button" class="btn-secondary" @click="adding = false">Cancel</button>
    </div>
  </form>

  <!-- List -->
  <section class="card mt-5 p-0">
    <div v-if="devices.items.length" class="border-b border-zinc-200 p-3 dark:border-zinc-800">
      <div class="relative max-w-xs">
        <Search class="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-zinc-400" />
        <input v-model="query" class="field pl-9" placeholder="Search by name or ID" aria-label="Search devices" />
      </div>
    </div>

    <div v-if="devices.loaded && !devices.items.length" class="flex flex-col items-center px-5 py-14 text-center">
      <Monitor class="size-8 text-zinc-300 dark:text-zinc-700" />
      <p class="mt-3 text-sm font-medium">No saved devices</p>
      <p class="mt-1 max-w-sm text-xs text-zinc-500">Save the computers you connect to so you don't have to remember their IDs.</p>
      <button v-if="!adding" class="btn-secondary mt-4" @click="openAdd()"><Plus class="size-4" /> Add device</button>
    </div>

    <p v-else-if="devices.items.length && !filtered.length" class="px-5 py-8 text-center text-sm text-zinc-500">
      No devices match “{{ query }}”.
    </p>

    <ul v-else class="divide-y divide-zinc-200 dark:divide-zinc-800">
      <li v-for="d in filtered" :key="d.id" class="flex items-center gap-3 px-4 py-3">
        <button
          class="icon-btn"
          :aria-label="d.favorite ? `Remove ${d.name} from favorites` : `Add ${d.name} to favorites`"
          :aria-pressed="d.favorite"
          @click="toggleFavorite(d)"
        >
          <Star class="size-4" :class="d.favorite ? 'fill-amber-400 text-amber-400' : ''" />
        </button>

        <div class="min-w-0 flex-1">
          <form v-if="editingId === d.id" class="flex items-center gap-1" @submit.prevent="submitRename(d)">
            <input
              :id="`rename-${d.id}`"
              v-model="editName"
              class="field h-8 max-w-xs py-1"
              maxlength="64"
              aria-label="Device name"
              @keydown.esc="editingId = null"
            />
            <button type="submit" class="icon-btn" aria-label="Save name"><Check class="size-4 text-teal-500" /></button>
            <button type="button" class="icon-btn" aria-label="Cancel rename" @click="editingId = null"><X class="size-4" /></button>
          </form>
          <p v-else class="truncate text-sm font-medium">{{ d.name }}</p>
          <p class="font-mono text-xs text-zinc-500">{{ d.deviceIdFormatted }}</p>
        </div>

        <span class="hidden text-xs text-zinc-500 md:inline">Added {{ formatDate(d.createdAt) }}</span>

        <template v-if="confirmingRemove === d.id">
          <span class="text-xs text-zinc-500">Remove?</span>
          <button class="btn-danger px-3 py-1 text-xs" @click="remove(d)">Remove</button>
          <button class="btn-secondary px-3 py-1 text-xs" @click="confirmingRemove = null">Keep</button>
        </template>
        <template v-else>
          <button class="btn-ghost text-xs" :title="`Put ${d.deviceIdFormatted} in the Connect box on Home`" @click="useOnDashboard(d)">
            Use <ArrowRight class="size-3.5" />
          </button>
          <button class="icon-btn" :aria-label="`Rename ${d.name}`" @click="startRename(d)"><Pencil class="size-4" /></button>
          <button class="icon-btn hover:!text-red-500" :aria-label="`Remove ${d.name}`" @click="confirmingRemove = d.id">
            <Trash2 class="size-4" />
          </button>
        </template>
      </li>
    </ul>
  </section>
</template>
