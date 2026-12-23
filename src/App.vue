<script setup lang="ts">
import { computed, onMounted } from "vue";
import { useRoute } from "vue-router";
import SideNav from "./components/SideNav.vue";
import ToastHost from "./components/ToastHost.vue";
import RequestDialog from "./components/RequestDialog.vue";
import { useSettingsStore } from "./stores/settings";
import { errorMessage } from "./lib/ipc";
import { toast } from "./lib/toast";

const route = useRoute();
const settings = useSettingsStore();
// Session and indicator windows render alone, without the app chrome.
const bare = computed(() => route.meta.bare === true);

onMounted(() => {
  settings.load().catch((e) => toast(errorMessage(e), "error"));
});
</script>

<template>
  <RouterView v-if="bare" />
  <div v-else class="flex h-full">
    <SideNav />
    <main class="flex-1 overflow-y-auto">
      <div class="mx-auto max-w-5xl px-8 py-7">
        <RouterView />
      </div>
    </main>
    <RequestDialog />
  </div>
  <ToastHost />
</template>
