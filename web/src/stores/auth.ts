import { defineStore } from "pinia";
import { onScopeDispose, ref } from "vue";
import {
  type AuthMeResponse,
  clearOfflineSnapshotsOnSignOut,
  fetchAuthMe,
  logout,
  resumeOfflineSnapshotWrites,
  type UserRecord,
} from "../api/client";
import { useDocSessionStore } from "./session";
import { useTeamsStore } from "./teams";

export const useAuthStore = defineStore("auth", () => {
  const demo = ref<AuthMeResponse["demo"]>(null);
  const loaded = ref<boolean>(false);
  const authenticated = ref<boolean>(false);
  const user = ref<UserRecord | null>(null);
  const oidcEnabled = ref<boolean>(false);
  const oidcDisplayName = ref<string | null>(null);
  const localAuthEnabled = ref<boolean>(false);
  const devOpenAccess = ref<boolean>(false);

  let inFlightLoad: Promise<AuthMeResponse> | null = null;

  const channel =
    typeof BroadcastChannel === "undefined" ? null : new BroadcastChannel("paraph_auth");
  if (channel) {
    channel.onmessage = ({ data }) => {
      if (data === "sign-out") {
        void clearSignedOutState().catch((err: unknown) => {
          console.error("Unable to clear offline snapshots after sign-out", err);
        });
      }
    };
    onScopeDispose(() => channel.close());
  }

  function currentAuthState(): AuthMeResponse {
    return {
      demo: demo.value,
      authenticated: authenticated.value,
      user: user.value,
      oidcEnabled: oidcEnabled.value,
      oidcDisplayName: oidcDisplayName.value,
      localAuthEnabled: localAuthEnabled.value,
      devOpenAccess: devOpenAccess.value,
    };
  }

  function applyAuthState(res: AuthMeResponse): void {
    demo.value = res.demo;
    authenticated.value = res.authenticated;
    if (user.value?.id !== res.user?.id) useTeamsStore().reset();
    user.value = res.user;
    oidcEnabled.value = res.oidcEnabled;
    oidcDisplayName.value = res.oidcDisplayName;
    localAuthEnabled.value = res.localAuthEnabled;
    devOpenAccess.value = res.devOpenAccess;
    loaded.value = true;
  }

  async function loadMe(force = false): Promise<AuthMeResponse> {
    if (loaded.value && !force) {
      return currentAuthState();
    }
    if (inFlightLoad !== null && !force) {
      return inFlightLoad;
    }

    const request = fetchAuthMe()
      .then((res) => {
        if (inFlightLoad !== request) {
          return currentAuthState();
        }
        applyAuthState(res);
        return res;
      })
      .finally(() => {
        if (inFlightLoad === request) {
          inFlightLoad = null;
        }
      });

    inFlightLoad = request;
    return request;
  }

  function invalidate() {
    inFlightLoad = null;
    loaded.value = false;
  }

  function setAuthenticatedUser(nextUser: UserRecord): void {
    inFlightLoad = null;
    resumeOfflineSnapshotWrites();
    authenticated.value = true;
    if (user.value?.id !== nextUser.id) useTeamsStore().reset();
    user.value = nextUser;
    loaded.value = true;
  }

  function clearSignedOutState(): Promise<void> {
    inFlightLoad = null;
    authenticated.value = false;
    user.value = null;
    loaded.value = true;
    useDocSessionStore().resetAll();
    useTeamsStore().reset();
    return clearOfflineSnapshotsOnSignOut();
  }

  function resetForServerChange(): void {
    inFlightLoad = null;
    applyAuthState({
      demo: null, authenticated: false, user: null, oidcEnabled: false, oidcDisplayName: null,
      localAuthEnabled: false, devOpenAccess: false,
    });
    loaded.value = false;
    resumeOfflineSnapshotWrites();
    useDocSessionStore().resetAll();
  }

  async function signOut(): Promise<void> {
    await logout();
    channel?.postMessage("sign-out");
    await clearSignedOutState();
  }

  return {
    demo,
    loaded,
    authenticated,
    user,
    oidcEnabled,
    oidcDisplayName,
    localAuthEnabled,
    devOpenAccess,
    applyAuthState,
    loadMe,
    invalidate,
    setAuthenticatedUser,
    resetForServerChange,
    signOut,
  };
});
