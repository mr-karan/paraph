import {
  App, Browser, Capacitor, Haptics, ImpactStyle, Keyboard, NotificationType,
  Preferences, Share, StatusBar, Style, registerPlugin,
  type PluginListenerHandle, type ShareOptions,
} from "../../../mobile/plugins";

export const HTTPS_REQUIRED = "This server requires HTTPS for sign-in. Use its HTTPS address or set the server's public_url to the LAN HTTP address.";

const SERVER_KEY = "paraph.serverUrl";
let serverUrl: string | null = null;

type SocketEvent =
  | { id: string; kind: "open" }
  | { id: string; kind: "message"; data: string }
  | { id: string; kind: "close"; code: number; reason: string };

interface NativeDownload {
  id: string;
  fileUrl: string;
}

interface NativeRequest {
  url: string;
  method: string;
  headers: Record<string, string>;
  body?: string;
}

interface NativeTransport {
  configure(options: { server: string }): Promise<void>;
  request(options: NativeRequest & { downloadName: string }): Promise<NativeDownload>;
  request(options: NativeRequest): Promise<{ status: number; headers: Record<string, string>; body: string }>;
  releaseDownload(options: { id: string }): Promise<void>;
  connect(options: { id: string; url: string }): Promise<void>;
  send(options: { id: string; data: string }): Promise<void>;
  disconnect(options: { id: string }): Promise<void>;
  authenticate(options: { url: string }): Promise<{ url: string }>;
  addListener(event: "socket", callback: (event: SocketEvent) => void): Promise<PluginListenerHandle>;
}

const transport = registerPlugin<NativeTransport>("ParaphTransport");

export function isNativeMobile(): boolean {
  return Capacitor.isNativePlatform();
}

export function getServerUrl(): string | null {
  return serverUrl;
}

export function parseServerUrl(raw: string): string {
  let url: URL;
  try {
    url = new URL(raw.trim());
  } catch {
    throw new Error("Enter a complete server URL, including https:// or http://.");
  }

  if ((url.protocol !== "https:" && url.protocol !== "http:") ||
      url.username || url.password || url.pathname !== "/" || url.search || url.hash) {
    throw new Error("Enter an HTTP or HTTPS server address without a path, query, or credentials.");
  }
  if (url.protocol === "http:" && !isLocalHost(url.hostname)) {
    throw new Error("Use HTTPS for a server outside your local network.");
  }
  return url.origin;
}

function isLocalHost(host: string): boolean {
  if (host === "localhost" || host.endsWith(".local") || host === "[::1]") return true;
  if (/^\[(?:f[cd][a-f0-9]{2}|fe[89ab][a-f0-9]):/i.test(host)) return true;
  const [first, second] = host.split(".").map(Number);
  return /^(?:[0-9]+\.){3}[0-9]+$/.test(host) && (
    first === 127 || first === 10 || (first === 192 && second === 168) ||
    (first === 172 && second !== undefined && second >= 16 && second <= 31) ||
    (first === 169 && second === 254)
  );
}

export async function initNativeServerUrl(): Promise<void> {
  if (!isNativeMobile()) return;
  document.documentElement.dataset.native = "true";
  const { value } = await Preferences.get({ key: SERVER_KEY });
  if (!value) return;
  const base = parseServerUrl(value);
  await transport.configure({ server: base });
  serverUrl = base;
}

export async function setServerUrl(raw: string): Promise<void> {
  if (!isNativeMobile()) return;
  const base = parseServerUrl(raw);
  await transport.configure({ server: base });
  await Preferences.set({ key: SERVER_KEY, value: base });
  serverUrl = base;
}

export async function clearServerUrl(): Promise<void> {
  if (!isNativeMobile()) return;
  await Preferences.remove({ key: SERVER_KEY });
  await transport.configure({ server: "" });
  serverUrl = null;
}

export function resolveApiUrl(path: string): string {
  return isNativeMobile() && serverUrl ? serverUrl + path : path;
}

export function listenForAppActivation(refresh: () => void): Promise<PluginListenerHandle> {
  return App.addListener("appStateChange", ({ isActive }) => {
    if (isActive) refresh();
  });
}

export function resolveWsUrl(path: string): string {
  if (isNativeMobile() && serverUrl) return serverUrl.replace(/^http/, "ws") + path;
  return `${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}${path}`;
}

function encodeBytes(bytes: Uint8Array): string {
  let binary = "";
  for (let offset = 0; offset < bytes.length; offset += 8192) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
  }
  return btoa(binary);
}

function decodeBytes(encoded: string): Uint8Array<ArrayBuffer> {
  const binary = atob(encoded);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index++) bytes[index] = binary.charCodeAt(index);
  return bytes;
}

export function apiFetch(path: string, init?: RequestInit): Promise<Response>;
export function apiFetch(path: string, init: RequestInit, downloadName: string): Promise<NativeDownload>;
export async function apiFetch(path: string, init: RequestInit = {}, downloadName?: string): Promise<Response | NativeDownload> {
  const url = resolveApiUrl(path);
  if (!isNativeMobile()) {
    if (downloadName !== undefined) throw new Error("Native download is unavailable.");
    return fetch(url, { credentials: "same-origin", ...init });
  }
  if (!serverUrl) throw new Error("Connect to a Paraph server first.");
  const nativeInit = { ...init, credentials: "include" } satisfies RequestInit;
  if (downloadName === undefined) return nativeFetch(url, nativeInit);
  const request = await bridgeRequest(url, nativeInit);
  return transport.request({ ...request, downloadName });
}

export async function shareApiDownload(path: string, filename: string): Promise<void> {
  const { id, fileUrl } = await apiFetch(path, {}, filename);
  try {
    await nativeShare({ files: [fileUrl] });
  } finally {
    await transport.releaseDownload({ id }).catch(reportNativeError);
  }
}

export function probeServer(base: string, path: "/healthz" | "/api/v1/health"): Promise<Response> {
  return nativeFetch(parseServerUrl(base) + path, { credentials: "omit" });
}

async function bridgeRequest(url: string, init: RequestInit): Promise<NativeRequest> {
  const request = new Request(url, init);
  return {
    url,
    method: request.method,
    headers: Object.fromEntries(request.headers),
    body: request.body ? encodeBytes(new Uint8Array(await request.arrayBuffer())) : undefined,
  };
}

async function nativeFetch(url: string, init: RequestInit): Promise<Response> {
  const request = await bridgeRequest(url, init);
  const result = await transport.request(request);
  const emptyBody = [204, 205, 304].includes(result.status) || request.method === "HEAD";
  return new Response(emptyBody ? null : decodeBytes(result.body), {
    status: result.status, headers: result.headers,
  });
}

class NativeSocket extends EventTarget {
  readyState: number = WebSocket.CONNECTING;
  private readonly id = crypto.randomUUID();
  private listener: PluginListenerHandle | null = null;

  constructor(url: string) {
    super();
    void this.connect(url);
  }

  private async connect(url: string): Promise<void> {
    try {
      this.listener = await transport.addListener("socket", (event) => {
        if (event.id !== this.id || this.readyState >= WebSocket.CLOSING) return;
        switch (event.kind) {
          case "open":
            this.readyState = WebSocket.OPEN;
            this.dispatchEvent(new Event("open"));
            break;
          case "message":
            this.dispatchEvent(new MessageEvent("message", { data: decodeBytes(event.data).buffer }));
            break;
          case "close":
            this.finish(event.code, event.reason);
            break;
        }
      });
      if (this.readyState === WebSocket.CONNECTING) await transport.connect({ id: this.id, url });
      else await this.listener.remove();
    } catch (error) {
      console.error("Unable to open native WebSocket", error);
      this.finish(1006, "");
    }
  }

  send(bytes: Uint8Array): void {
    if (this.readyState !== WebSocket.OPEN) return;
    void transport.send({ id: this.id, data: encodeBytes(bytes) }).catch((error: unknown) => {
      console.error("Native WebSocket send failed", error);
      this.close(1006);
    });
  }

  close(code = 1000, reason = ""): void {
    if (this.readyState === WebSocket.CLOSED) return;
    void transport.disconnect({ id: this.id }).catch(reportNativeError);
    this.finish(code, reason);
  }

  private finish(code: number, reason: string): void {
    if (this.readyState === WebSocket.CLOSED) return;
    this.readyState = WebSocket.CLOSED;
    void this.listener?.remove().catch(reportNativeError);
    this.dispatchEvent(new CloseEvent("close", { code, reason }));
  }

  addEventListener<K extends keyof WebSocketEventMap>(
    type: K, listener: (event: WebSocketEventMap[K]) => void,
  ): void;
  addEventListener(type: string, listener: EventListenerOrEventListenerObject | null): void;
  addEventListener(type: string, listener: EventListenerOrEventListenerObject | null): void {
    super.addEventListener(type, listener);
  }
}

type CollabSocket = Pick<WebSocket, "readyState" | "close"> & {
  send(bytes: Uint8Array): void;
  addEventListener<K extends keyof WebSocketEventMap>(
    type: K, listener: (event: WebSocketEventMap[K]) => void,
  ): void;
};

export function openSocket(url: string): CollabSocket {
  if (isNativeMobile()) return new NativeSocket(url);
  const socket = new WebSocket(url);
  socket.binaryType = "arraybuffer";
  return socket;
}

function reportNativeError(error: unknown): void {
  console.error("Native Paraph operation failed", error);
}

export function hapticLight(): void {
  if (isNativeMobile()) void Haptics.impact({ style: ImpactStyle.Light }).catch(reportNativeError);
}

export function hapticSuccess(): void {
  if (isNativeMobile()) void Haptics.notification({ type: NotificationType.Success }).catch(reportNativeError);
}

export function hapticWarning(): void {
  if (isNativeMobile()) void Haptics.notification({ type: NotificationType.Warning }).catch(reportNativeError);
}

export async function nativeShare(options: ShareOptions): Promise<void> {
  if (!isNativeMobile()) return;
  try {
    await Share.share(options);
  } catch (error) {
    if (typeof error !== "object" || error === null ||
        !("message" in error) || error.message !== "Share canceled") throw error;
  }
}

export function syncNativeTheme(theme: "light" | "dark"): void {
  if (!isNativeMobile()) return;
  const color = theme === "light" ? "#F7F5F0" : "#141619";
  document.documentElement.style.setProperty("--native-chrome", color);
  void StatusBar.setStyle({ style: theme === "light" ? Style.Light : Style.Dark }).catch(reportNativeError);
}

export function initNativeKeyboard(): void {
  if (!isNativeMobile()) return;
  function setHeight(height: number): void {
    document.documentElement.style.setProperty("--keyboard-height", `${height}px`);
  }
  void Keyboard.addListener("keyboardWillShow", (event) => setHeight(event.keyboardHeight)).catch(reportNativeError);
  void Keyboard.addListener("keyboardWillHide", () => setHeight(0)).catch(reportNativeError);
}

export async function openOidcBrowser(url: string): Promise<string | null> {
  if (Capacitor.getPlatform() === "ios") return (await transport.authenticate({ url })).url;
  await Browser.open({ url });
  return null;
}

export async function closeOidcBrowser(): Promise<void> {
  if (Capacitor.getPlatform() !== "ios") await Browser.close();
}

export async function listenForNativeLinks(open: (url: string) => Promise<void>): Promise<void> {
  if (!isNativeMobile()) return;
  let initialEventUrl: string | undefined;
  await App.addListener("appUrlOpen", ({ url }) => {
    initialEventUrl = url;
    void open(url).catch(reportNativeError);
  });
  const launch = await App.getLaunchUrl();
  if (launch?.url && launch.url !== initialEventUrl) await open(launch.url);
}
