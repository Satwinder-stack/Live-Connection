import { createRouter, createWebHashHistory } from "vue-router";
import DashboardView from "./views/DashboardView.vue";
import DevicesView from "./views/DevicesView.vue";
import SettingsView from "./views/SettingsView.vue";

// `bare` routes render without the sidebar: they live in their own windows.
export const router = createRouter({
  history: createWebHashHistory(),
  routes: [
    { path: "/", name: "home", component: DashboardView },
    { path: "/devices", name: "devices", component: DevicesView },
    { path: "/settings", name: "settings", component: SettingsView },
    { path: "/session/:id", name: "session", component: () => import("./views/SessionView.vue"), meta: { bare: true } },
    { path: "/indicator", name: "indicator", component: () => import("./views/IndicatorView.vue"), meta: { bare: true } },
  ],
});
