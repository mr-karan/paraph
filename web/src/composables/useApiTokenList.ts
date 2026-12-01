import { onScopeDispose, ref, shallowRef } from "vue";
import type { ApiTokenListResponse } from "../api/client";

export function useApiTokenList<T extends ApiTokenListResponse>(load: () => Promise<T>) {
  const list = shallowRef<T>();
  const loading = ref(false);
  const error = ref("");
  let sequence = 0;
  onScopeDispose(() => { sequence += 1; });

  async function refresh() {
    const request = ++sequence;
    loading.value = true;
    error.value = "";
    try {
      const response = await load();
      if (request === sequence) list.value = response;
    } catch (err) {
      if (request === sequence) error.value = err instanceof Error ? err.message : "Could not load tokens.";
    } finally {
      if (request === sequence) loading.value = false;
    }
  }

  return { list, loading, error, refresh };
}
