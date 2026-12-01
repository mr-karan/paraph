import type { Router } from "vue-router";
import { ApiClientError, completeNativeOidc, startNativeOidc } from "../api/client";
import { useAuthStore } from "../stores/auth";
import { sanitizeSafeNextPath } from "../utils/redirect";
import { closeOidcBrowser, getServerUrl, openOidcBrowser } from "./native";

let pending: { flowId: string; state: string; server: string; next: string } | null = null;

export async function signInWithNativeOidc(router: Router, next: string): Promise<void> {
  const server = getServerUrl();
  if (!server) throw new Error("Connect to a Paraph server first.");
  const flow = await startNativeOidc();
  const state = new URL(flow.authorizeUrl).searchParams.get("state");
  if (!state) throw new Error("The server returned an invalid sign-in request.");
  pending = { flowId: flow.flowId, state, server, next: sanitizeSafeNextPath(next) };
  try {
    const callback = await openOidcBrowser(flow.authorizeUrl);
    if (callback) await openNativeLink(router, callback);
  } catch (error) {
    if (pending?.flowId === flow.flowId) pending = null;
    throw error;
  }
}

export async function openNativeLink(router: Router, raw: string): Promise<void> {
  const url = new URL(raw);
  if (url.protocol !== "paraph:" || url.username || url.password || url.port) return;
  if (url.hostname === "auth" && url.pathname === "/callback") {
    const flow = pending;
    if (!flow || flow.server !== getServerUrl() || flow.state !== url.searchParams.get("state")) return;
    pending = null;
    try {
      await closeOidcBrowser();
      const code = url.searchParams.get("code");
      if (!code) throw new Error("Your identity provider rejected the sign-in request.");
      const user = await completeNativeOidc(flow.flowId, code, flow.state);
      const auth = useAuthStore();
      auth.setAuthenticatedUser(user);
      await auth.loadMe(true);
      await router.replace(flow.next);
    } catch (error) {
      console.error("Native sign-in failed", error);
      const code = error instanceof ApiClientError && error.code === "SECURE_COOKIE_REJECTED"
        ? "secure_cookie_rejected"
        : "oidc_failed";
      await router.replace({ name: "login", query: { next: flow.next, error: code } });
    }
    return;
  }
  if (!/^\/[a-zA-Z0-9_-]+$/.test(url.pathname)) return;
  if (url.hostname === "d") await router.push(`/d${url.pathname}${url.hash}`);
  if (url.hostname === "s") await router.push(`/s${url.pathname}`);
}
