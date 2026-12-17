import { computed, onScopeDispose, ref, shallowRef, watch, type Ref } from "vue";
import { useAuthStore } from "../stores/auth";
import { useDocSessionStore } from "../stores/session";
import { useTeamsStore } from "../stores/teams";

const storageKey = "paraph.documentsOpen";

/** Folder ids opened in the panel. Kept here so hiding the panel does not close them. */
export const openFolders = ref(new Set<string>());

/** Decides when the Documents panel shows. It shares the left side with the outline. */
export function useDocumentSidebar(outlineVisible: Ref<boolean>, closeOutline: () => void) {
  const auth = useAuthStore();
  const session = useDocSessionStore();
  const teams = useTeamsStore();

  // Kept while the next document loads, so the panel does not flicker between documents.
  const space = shallowRef<{ teamId: string | null; name: string; showByDefault: boolean } | null>(null);
  watch(() => [session.docUuid, session.docTeamId, session.docFolderId, teams.mine, auth.user], () => {
    if (!session.docUuid) return;
    const teamId = session.docTeamId;
    // Someone with only a share link cannot list the space around the document.
    const member = auth.devOpenAccess || (auth.authenticated &&
      (teamId ? teams.mine.some(team => team.id === teamId) : session.docOwnerId === auth.user?.id));
    if (!member) {
      space.value = null;
      return;
    }
    // Once shown for a filed document, the panel stays while you browse the same space.
    const stay = space.value?.teamId === teamId && space.value.showByDefault;
    space.value = {
      teamId,
      name: teamId ? session.docTeamName ?? "Team" : "Personal",
      showByDefault: stay || Boolean(teamId || session.docFolderId),
    };
  }, { immediate: true });

  const wideQuery = matchMedia("(width >= 1120px)");
  const wide = ref(wideQuery.matches);
  const updateWide = () => { wide.value = wideQuery.matches; };
  wideQuery.addEventListener("change", updateWide);
  onScopeDispose(() => wideQuery.removeEventListener("change", updateWide));

  const preference = ref<string | null>(null);
  try {
    preference.value = localStorage.getItem(storageKey);
  } catch {
    // The panel still works when storage is unavailable.
  }
  // On a small screen the panel covers part of the document, so it opens only on request.
  const openOnSmallScreen = ref(false);
  watch(() => session.docId, () => { openOnSmallScreen.value = false; });

  const open = computed(() => {
    if (!space.value || outlineVisible.value) return false;
    if (!wide.value) return openOnSmallScreen.value;
    return preference.value === null ? space.value.showByDefault : preference.value === "true";
  });

  function toggle() {
    const next = !open.value;
    if (next && outlineVisible.value) closeOutline();
    if (!wide.value) {
      openOnSmallScreen.value = next;
      return;
    }
    preference.value = String(next);
    try {
      localStorage.setItem(storageKey, preference.value);
    } catch {
      // Keep the preference for the current session.
    }
  }

  return { space, open, toggle };
}
