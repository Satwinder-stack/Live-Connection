import { onBeforeUnmount, ref } from "vue";

/** A reactive `Date.now()` that ticks every `ms` milliseconds (for live session timers). */
export function useNow(ms = 1000) {
  const now = ref(Date.now());
  const t = setInterval(() => (now.value = Date.now()), ms);
  onBeforeUnmount(() => clearInterval(t));
  return now;
}
