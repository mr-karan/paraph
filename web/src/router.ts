import { createRouter, createWebHistory } from "vue-router";
import ParaphEditor from "./components/ParaphEditor.vue";

export const router = createRouter({
  history: createWebHistory(),
  routes: [
    {
      path: "/",
      redirect: "/d/welcome",
    },
    {
      path: "/d/:slug",
      name: "document",
      component: ParaphEditor,
    },
  ],
});
