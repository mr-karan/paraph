import { createRouter, createWebHistory } from "vue-router";
import DocsHome from "./components/DocsHome.vue";
import LinkPasswordView from "./components/LinkPasswordView.vue";
import LoginView from "./components/LoginView.vue";
import ParaphEditor from "./components/ParaphEditor.vue";
import { useAuthStore } from "./stores/auth";

export const router = createRouter({
  history: createWebHistory(),
  routes: [
    {
      path: "/",
      name: "home",
      component: DocsHome,
    },
    {
      path: "/login",
      name: "login",
      component: LoginView,
    },
    {
      path: "/link-password",
      name: "link-password",
      component: LinkPasswordView,
    },
    {
      path: "/d/:slug",
      name: "document",
      component: ParaphEditor,
    },
  ],
});

router.beforeEach(async (to) => {
  const authStore = useAuthStore();
  try {
    await authStore.loadMe();
  } catch {
    // Allow navigation to render its own error or retry if auth/me is transiently unreachable.
    return true;
  }

  if (
    to.name === "home" &&
    !authStore.devOpenAccess &&
    !authStore.authenticated
  ) {
    return {
      name: "login",
      query: { next: to.fullPath || "/" },
    };
  }

  return true;
});
