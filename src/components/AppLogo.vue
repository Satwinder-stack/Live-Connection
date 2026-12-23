<script setup lang="ts">
// Connected mark: one screen reaching another. Original artwork.
defineProps<{ size?: number }>();
</script>

<template>
  <svg :width="size ?? 32" :height="size ?? 32" viewBox="0 0 64 64" aria-hidden="true">
    <defs>
      <linearGradient id="od-grad" x1="0" y1="0" x2="1" y2="1">
        <stop offset="0" stop-color="#14b8a6" />
        <stop offset="1" stop-color="#0e7490" />
      </linearGradient>
    </defs>
    <rect width="64" height="64" rx="15" fill="url(#od-grad)" />
    <rect x="11" y="14" width="27" height="20" rx="3.5" fill="none" stroke="#fff" stroke-width="4" />
    <rect x="26" y="29" width="27" height="20" rx="3.5" fill="#fff" />
    <path d="M33 39h13m-4-4 4 4-4 4" fill="none" stroke="#0e7490" stroke-width="3" stroke-linecap="round" stroke-linejoin="round" />
  </svg>
</template>
