import type { CapacitorConfig } from "@capacitor/cli";
import { KeyboardResize } from "@capacitor/keyboard";

const config: CapacitorConfig = {
  appId: "dev.mrkaran.paraph",
  appName: "Paraph",
  webDir: "../web/dist",
  backgroundColor: "#F7F5F0",
  server: {
    hostname: "localhost",
    iosScheme: "capacitor",
  },
  plugins: {
    Keyboard: { resize: KeyboardResize.None },
  },
};

export default config;
