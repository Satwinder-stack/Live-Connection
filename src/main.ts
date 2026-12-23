import { createApp } from "vue";
import { createPinia } from "pinia";
import App from "./App.vue";
import { router } from "./router";
import "./styles.css";
import { loadAppInfo } from "./lib/platform";

// Know the OS before the first view renders, so host-only settings never flash on a Mac.
void loadAppInfo()
  .catch(() => undefined)
  .finally(() => createApp(App).use(createPinia()).use(router).mount("#app"));
