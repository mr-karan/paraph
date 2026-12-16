import { createPinia } from "pinia";
import { createApp } from "vue";
import App from "./App.vue";
import { parseAuthMeResponse } from "./api/client";
import { router } from "./router";
import { initNativeKeyboard, initNativeServerUrl, isNativeMobile, listenForNativeLinks } from "./mobile/native";
import { useAuthStore } from "./stores/auth";
import { useDocSessionStore } from "./stores/session";
import "./styles/editorial.css";

async function mountApp(): Promise<void> {
  if (isNativeMobile()) {
    try {
      await initNativeServerUrl();
    } catch (error) {
      console.error("Unable to load the saved Paraph server", error);
    }
    initNativeKeyboard();
  }

  // Earlier versions cached snapshots that the editor never restored.
  try {
    window.indexedDB?.deleteDatabase("paraph_offline_v1");
  } catch {
    // Storage can be disabled.
  }

  const app = createApp(App);
  const pinia = createPinia();
  app.use(pinia);
  if (isNativeMobile()) {
    const session = useDocSessionStore(pinia);
    session.setTheme(session.theme);
  } else {
    const block = document.getElementById("paraph-session");
    if (block) {
      block.remove();
      try {
        const payload: unknown = JSON.parse(block.textContent ?? "");
        if (typeof payload === "object" && payload !== null && "data" in payload) {
          useAuthStore(pinia).applyAuthState(parseAuthMeResponse(payload.data));
        }
      } catch {
        // The router loads auth/me when the embedded session is unavailable.
      }
    }
  }
  app.use(router);
  app.mount("#app");

  if (isNativeMobile()) {
    const [{ openNativeLink }] = await Promise.all([import("./mobile/navigation"), router.isReady()]);
    await listenForNativeLinks((url) => openNativeLink(router, url));
  }
}

void mountApp().catch((error: unknown) => console.error("Unable to start Paraph", error));
