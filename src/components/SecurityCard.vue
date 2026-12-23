<script setup lang="ts">
// Settings → Security: unattended access (off by default), its password, what unattended
// sessions may do, and the devices trusted to use it.
import { computed, onMounted, ref } from "vue";
import { KeyRound, ShieldOff, Trash2 } from "lucide-vue-next";
import ToggleSwitch from "./ToggleSwitch.vue";
import ServiceSection from "./ServiceSection.vue";
import { api, errorMessage, type UnattendedPermissions, type UnattendedStatus } from "../lib/ipc";
import { formatDateTime } from "../lib/format";
import { toast } from "../lib/toast";

const status = ref<UnattendedStatus | null>(null);
const busy = ref(false);
const editing = ref(false);
const pw = ref("");
const pw2 = ref("");
const pwError = ref<string | null>(null);

onMounted(load);
async function load() {
  try {
    status.value = await api.getUnattendedStatus();
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

async function run(fn: () => Promise<UnattendedStatus>, done?: string) {
  busy.value = true;
  try {
    status.value = await fn();
    if (done) toast(done, "success");
    return true;
  } catch (e) {
    toast(errorMessage(e), "error");
    return false;
  } finally {
    busy.value = false;
  }
}

const mismatch = computed(() => pw2.value.length > 0 && pw.value !== pw2.value);
async function savePassword() {
  pwError.value = null;
  if (pw.value !== pw2.value) {
    pwError.value = "The two passwords are different.";
    return;
  }
  busy.value = true;
  try {
    status.value = await api.setUnattendedPassword(pw.value);
    pw.value = pw2.value = "";
    editing.value = false;
    toast("Password saved. Only a verifier is stored, never the password itself.", "success");
  } catch (e) {
    pwError.value = errorMessage(e);
  } finally {
    busy.value = false;
  }
}

function setEnabled(on: boolean) {
  run(() => api.setUnattendedEnabled(on), on ? "Unattended access is on." : "Unattended access is off.");
}

function setPerm(key: keyof UnattendedPermissions, on: boolean) {
  if (!status.value) return;
  run(() => api.setUnattendedPermissions({ ...status.value!.permissions, [key]: on }));
}

const permRows: { key: keyof UnattendedPermissions; label: string }[] = [
  { key: "mouse", label: "Control the mouse" },
  { key: "keyboard", label: "Use the keyboard" },
  { key: "clipboard", label: "Share the clipboard" },
  { key: "audio", label: "Hear this computer's sound" },
  { key: "files", label: "Send files (saved in Downloads\\Connected)" },
];
</script>

<template>
  <section class="card" aria-labelledby="security">
    <h2 id="security" class="card-title">Security: unattended access</h2>
    <p class="mt-1 text-sm text-zinc-500">
      Lets devices you trust connect without anyone pressing Accept, after entering a password you set. Use it for
      your own computers only. Every unattended session still shows the red bar and a Windows notification.
    </p>

    <template v-if="status">
      <div class="mt-4 flex items-center justify-between gap-6">
        <div>
          <p class="text-sm font-medium">Allow unattended access</p>
          <p class="text-xs text-zinc-500">
            {{ status.passwordSet ? "Turning this off stops new unattended connections at once." : "Set a password first." }}
          </p>
        </div>
        <ToggleSwitch
          label="Allow unattended access"
          :model-value="status.enabled"
          :disabled="busy || (!status.passwordSet && !status.enabled)"
          @update:model-value="setEnabled($event)"
        />
      </div>

      <!-- Password -->
      <div class="mt-4 border-t border-zinc-200 pt-4 dark:border-zinc-800">
        <div class="flex items-center justify-between gap-4">
          <p class="flex items-center gap-2 text-sm">
            <KeyRound class="size-4 text-zinc-400" />
            {{ status.passwordSet ? "A password is set." : "No password set." }}
          </p>
          <div class="flex gap-2">
            <button v-if="!editing" class="btn-secondary h-8 px-3 text-xs" :disabled="busy" @click="editing = true">
              {{ status.passwordSet ? "Change password" : "Set password" }}
            </button>
            <button
              v-if="status.passwordSet && !editing"
              class="btn-secondary h-8 px-3 text-xs"
              :disabled="busy"
              @click="run(() => api.clearUnattendedPassword(), 'Password removed; unattended access is off.')"
            >
              Remove password
            </button>
          </div>
        </div>
        <form v-if="editing" class="mt-3 space-y-2" @submit.prevent="savePassword">
          <input
            v-model="pw"
            type="password"
            class="field h-9"
            placeholder="New password (at least 12 characters)"
            autocomplete="new-password"
            aria-label="New unattended access password"
          />
          <input
            v-model="pw2"
            type="password"
            class="field h-9"
            :class="mismatch ? '!border-red-500' : ''"
            placeholder="Repeat the password"
            autocomplete="new-password"
            aria-label="Repeat the password"
          />
          <p v-if="pwError" class="text-xs text-red-500" role="alert">{{ pwError }}</p>
          <div class="flex gap-2">
            <button type="submit" class="btn-primary h-8 px-3 text-xs" :disabled="busy || !pw || mismatch">Save password</button>
            <button type="button" class="btn-secondary h-8 px-3 text-xs" @click="(editing = false), (pw = pw2 = ''), (pwError = null)">
              Cancel
            </button>
          </div>
        </form>
      </div>

      <!-- Permissions -->
      <fieldset class="mt-4 space-y-2 border-t border-zinc-200 pt-4 text-sm dark:border-zinc-800">
        <legend class="text-sm font-medium">Unattended sessions may</legend>
        <p class="text-xs text-zinc-500">They can always see the screen. You can change these during a session in the red bar.</p>
        <label v-for="r in permRows" :key="r.key" class="flex cursor-pointer items-center gap-2">
          <input
            type="checkbox"
            class="size-4 accent-teal-600"
            :checked="status.permissions[r.key]"
            :disabled="busy"
            @change="setPerm(r.key, ($event.target as HTMLInputElement).checked)"
          />
          {{ r.label }}
        </label>
      </fieldset>

      <!-- Trusted devices -->
      <div class="mt-4 border-t border-zinc-200 pt-4 dark:border-zinc-800">
        <p class="text-sm font-medium">Trusted devices</p>
        <p class="text-xs text-zinc-500">
          Trust a device by ticking "Trust this device for unattended access" when you accept its request. If its
          identity key changes (for example after a reinstall), it must be trusted again.
        </p>
        <ul v-if="status.trusted.length" class="mt-2 divide-y divide-zinc-200 dark:divide-zinc-800">
          <li v-for="d in status.trusted" :key="d.deviceId" class="flex items-center gap-3 py-2 text-sm">
            <div class="min-w-0 flex-1">
              <p class="truncate font-medium">{{ d.label }}</p>
              <p class="truncate font-mono text-xs text-zinc-500" :title="`Key fingerprint ${d.fingerprint}`">
                {{ d.deviceIdFormatted }} · trusted {{ formatDateTime(d.addedAt) }}
              </p>
            </div>
            <button
              class="btn-secondary h-8 px-3 text-xs"
              :disabled="busy"
              :aria-label="`Revoke trust for ${d.label}`"
              @click="run(() => api.revokeTrustedDevice(d.deviceId), `${d.label} is no longer trusted.`)"
            >
              <Trash2 class="size-3.5" /> Revoke
            </button>
          </li>
        </ul>
        <p v-else class="mt-2 flex items-center gap-2 text-sm text-zinc-500">
          <ShieldOff class="size-4" /> No trusted devices.
        </p>
      </div>

      <ServiceSection :unattended-on="status.enabled" />
    </template>
  </section>
</template>
