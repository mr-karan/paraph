import { defineAsyncComponent, shallowRef, type AsyncComponentLoader, type Component, type Ref } from "vue";

export const chunkLoadFailure = shallowRef<{ message: string; href: string } | null>(null);

export function reportChunkLoadFailure(message: string, href = window.location.href) {
  chunkLoadFailure.value = { message, href };
}

export function defineLazyTool<T extends Component>(
  loader: AsyncComponentLoader<T>,
  options: { name: string; open: Ref<boolean>; onFailure?: (wasOpen: boolean) => void },
): T {
  return defineAsyncComponent({
    loader,
    errorComponent: () => null,
    onError(_error, _retry, fail) {
      const wasOpen = options.open.value;
      options.open.value = false;
      options.onFailure?.(wasOpen);
      if (wasOpen) reportChunkLoadFailure(`Could not load ${options.name}.`);
      fail();
    },
  });
}
