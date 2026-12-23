<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { api, errorMessage, type ServiceView } from "../lib/ipc";
import { appInfo } from "../lib/platform";
import { toast } from "../lib/toast";

const busy = ref(false);
const svc = ref<ServiceView | null>(null);

onMounted(async () => {
  svc.value = await api.getServiceStatus();
});

/** The service can be used for this: it's installed, or its installer is next to the app. */
const serviceUsable = computed(() => !!svc.value?.supported && (svc.value.installed || svc.value.installerFound));
const allowed = computed(() => svc.value?.elevatedInputAllowed === true);

// Both actions show Windows' administrator prompt; nothing changes if it is declined. Only a
// click here can start them: the other computer can't.
async function setAllowed(el: HTMLInputElement) {
  const on = el.checked;
  busy.value = true;
  try {
    svc.value = await api.setElevatedInput(on);
    toast(on ? "Administrator windows can be controlled." : "Administrator windows are protected again.", "success");
  } catch (e) {
    toast(errorMessage(e), "error");
  } finally {
    busy.value = false;
    el.checked = allowed.value; // a declined prompt leaves it as it was
  }
}

async function restart() {
  busy.value = true;
  try {
    await api.restartAsAdmin();
  } catch (e) {
    toast(errorMessage(e), "error");
    busy.value = false;
  }
}
</script>

<template>
  <section class="card" aria-labelledby="admin-windows">
    <h2 id="admin-windows" class="card-title">Apps that run as administrator</h2>
    <p class="mt-1 text-sm text-zinc-500">
      Windows keeps the mouse and keyboard of someone controlling this PC away from apps that run as administrator,
      such as Device Manager. They see the app but can't click or type in it.
    </p>

    <div v-if="serviceUsable && svc" class="mt-4">
      <label class="flex items-start gap-3 text-sm">
        <input
          type="checkbox"
          class="mt-0.5"
          :checked="allowed"
          :disabled="busy || (svc.installed && svc.elevatedInputAllowed === null)"
          @change="setAllowed($event.target as HTMLInputElement)"
        />
        <span>
          Allow control of administrator windows
          <span class="block text-xs text-zinc-500">
            The Connected service passes their mouse and keyboard to those apps too, during sessions where you allowed
            them. Needs administrator approval. Windows' own approval prompts stay out of reach.
          </span>
          <span v-if="svc.installed && svc.elevatedInputAllowed === null" class="block text-xs text-zinc-500">
            The service isn't running, so this can't be read or changed right now.
          </span>
        </span>
      </label>
    </div>

    <div class="mt-4 flex flex-wrap items-center gap-3 text-sm">
      <template v-if="appInfo?.elevated">
        <span>Connected runs as administrator now, so the other computer can control those apps too, until you restart Connected normally.</span>
      </template>
      <template v-else>
        <button class="btn-secondary" :disabled="busy" @click="restart">Restart Connected as administrator</button>
        <span class="text-xs text-zinc-500">For this time only. Windows asks for approval. Not possible during a session.</span>
      </template>
    </div>
  </section>
</template>
