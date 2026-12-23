<script setup lang="ts">
import { CircleAlert, CircleCheck, Info, X } from "lucide-vue-next";
import { dismissToast, toasts } from "../lib/toast";

const icons = { success: CircleCheck, error: CircleAlert, info: Info };
const tone = {
  success: "text-teal-500",
  error: "text-red-500",
  info: "text-sky-500",
};
</script>

<template>
  <div class="pointer-events-none fixed right-5 bottom-5 z-50 flex w-80 flex-col gap-2" aria-live="polite">
    <TransitionGroup
      enter-from-class="translate-y-2 opacity-0"
      enter-active-class="transition duration-200"
      leave-to-class="opacity-0"
      leave-active-class="transition duration-150"
    >
      <div
        v-for="t in toasts"
        :key="t.id"
        class="pointer-events-auto flex items-start gap-3 rounded-lg border border-zinc-200 bg-white p-3 text-sm shadow-lg dark:border-zinc-700 dark:bg-zinc-900"
        :role="t.kind === 'error' ? 'alert' : 'status'"
      >
        <component :is="icons[t.kind]" class="mt-0.5 size-4 shrink-0" :class="tone[t.kind]" />
        <p class="flex-1 text-zinc-800 dark:text-zinc-200">{{ t.text }}</p>
        <button class="text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200" aria-label="Dismiss" @click="dismissToast(t.id)">
          <X class="size-4" />
        </button>
      </div>
    </TransitionGroup>
  </div>
</template>
