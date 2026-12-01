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

export const useAuthStore = defineStore("auth", () => {
  const loaded = ref<boolean>(false);
  const authenticated = ref<boolean>(false);
  const user = ref<UserRecord | null>(null);
  const oidcEnabled = ref<boolean>(false);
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
      authenticated: authenticated.value,
      user: user.value,
      oidcEnabled: oidcEnabled.value,
      localAuthEnabled: localAuthEnabled.value,
      devOpenAccess: devOpenAccess.value,
    };
  }

  function applyAuthState(res: AuthMeResponse): void {
    authenticated.value = res.authenticated;
    user.value = res.user;
    oidcEnabled.value = res.oidcEnabled;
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
    user.value = nextUser;
    loaded.value = true;
  }

  function clearSignedOutState(): Promise<void> {
    inFlightLoad = null;
    authenticated.value = false;
    user.value = null;
    loaded.value = true;
    useDocSessionStore().resetAll();
    return clearOfflineSnapshotsOnSignOut();
  }

  async function signOut(): Promise<void> {
    await logout();
    channel?.postMessage("sign-out");
    await clearSignedOutState();
  }

  return {
    loaded,
    authenticated,
    user,
    oidcEnabled,
    localAuthEnabled,
    devOpenAccess,
    loadMe,
    invalidate,
    setAuthenticatedUser,
    signOut,
  };
});
