import { createRouter, createWebHistory } from "vue-router";
import { useAuthStore } from "./stores/auth";
import { reportChunkLoadFailure } from "./utils/chunk-load";
import { ensureParaphCoreWasm } from "./wasm/bridge";

export const router = createRouter({
  history: createWebHistory(),
  routes: [
    {
      path: "/",
      name: "home",
      component: () => import("./components/DocsHome.vue"),
    },
    {
      path: "/admin",
      name: "admin",
      component: () => import("./components/AdminConsoleView.vue"),
    },
    {
      path: "/settings/tokens",
      name: "api-tokens",
      component: () => import("./components/ApiTokensView.vue"),
    },
    {
      path: "/login",
      name: "login",
      component: () => import("./components/LoginView.vue"),
    },
    {
      path: "/link-password",
      name: "link-password",
      component: () => import("./components/LinkPasswordView.vue"),
    },
    {
      path: "/d/:slug",
      name: "document",
      component: () => {
        const auth = useAuthStore();
        if (auth.authenticated || auth.devOpenAccess) {
          // Start compiling while the route loads. The editor handles initialization failures.
          void ensureParaphCoreWasm().catch(() => undefined);
        }
        return import("./components/ParaphEditor.vue");
      },
    },
  ],
});

router.beforeEach(async (to) => {
  const authStore = useAuthStore();
  if (!authStore.loaded) {
    if (to.name === "document") {
      // The editor joins this request while its modules load.
      void authStore.loadMe().catch(() => undefined);
      return true;
    }
    try {
      await authStore.loadMe();
    } catch {
      // Allow navigation to render its own error or retry if auth/me is transiently unreachable.
      return true;
    }
  }

  if (
    (to.name === "home" || to.name === "admin" || to.name === "api-tokens") &&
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

router.onError((_error, to) => {
  reportChunkLoadFailure("Could not open this page.", router.resolve(to).href);
});
