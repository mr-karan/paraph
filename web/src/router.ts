import { createRouter, createWebHistory } from "vue-router";
import DocsHome from "./components/DocsHome.vue";
import ParaphEditor from "./components/ParaphEditor.vue";

export const router = createRouter({
  history: createWebHistory(),
  routes: [
    {
      path: "/",
      name: "home",
      component: DocsHome,
    },
    {
      path: "/d/:slug",
      name: "document",
      component: ParaphEditor,
    },
  ],
});
