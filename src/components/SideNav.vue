<script setup lang="ts">
import { LayoutDashboard, Monitor, Settings } from "lucide-vue-next";
import AppLogo from "./AppLogo.vue";

const links = [
  { to: "/", label: "Home", icon: LayoutDashboard },
  { to: "/devices", label: "Devices", icon: Monitor },
  { to: "/settings", label: "Settings", icon: Settings },
];
</script>

<template>
  <nav class="flex w-56 shrink-0 flex-col border-r border-zinc-200 bg-white px-3 py-5 dark:border-zinc-800 dark:bg-zinc-900/40">
    <div class="mb-8 flex items-center gap-2.5 px-2">
      <AppLogo :size="30" />
      <span class="text-lg font-semibold tracking-tight" style="font-family: var(--font-display)">Connected</span>
    </div>
    <ul class="space-y-1">
      <li v-for="l in links" :key="l.to">
        <RouterLink
          :to="l.to"
          class="flex items-center gap-3 rounded-lg px-3 py-2 text-sm font-medium text-zinc-600 transition-colors hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800/70 dark:hover:text-zinc-100"
          exact-active-class="!bg-teal-500/10 !text-teal-700 dark:!text-teal-300"
        >
          <component :is="l.icon" class="size-4.5" />
          {{ l.label }}
        </RouterLink>
      </li>
    </ul>
  </nav>
</template>
