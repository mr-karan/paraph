import { createPinia } from "pinia";
import { createApp } from "vue";
import App from "./App.vue";
import { router } from "./router";
import { initNativeKeyboard, initNativeServerUrl, isNativeMobile, listenForNativeLinks } from "./mobile/native";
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

  const app = createApp(App);
  const pinia = createPinia();
  app.use(pinia);
  if (isNativeMobile()) {
    const session = useDocSessionStore(pinia);
    session.setTheme(session.theme);
  }
  app.use(router);
  app.mount("#app");

  if (isNativeMobile()) {
    const [{ openNativeLink }] = await Promise.all([import("./mobile/navigation"), router.isReady()]);
    await listenForNativeLinks((url) => openNativeLink(router, url));
  }
}

void mountApp().catch((error: unknown) => console.error("Unable to start Paraph", error));
