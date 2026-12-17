import { Node, type Editor, type JSONContent } from "@tiptap/core";
import { Plugin, type Transaction } from "@tiptap/pm/state";
import { apiFetch, isNativeMobile } from "../mobile/native";
import { isUploadableImage, uploadAttachment } from "../api/client";

const attachmentPath = /^\/api\/v1\/attachments\/[a-fA-F0-9]{8}(?:-[a-fA-F0-9]{4}){3}-[a-fA-F0-9]{12}$/;

export function isSafeImageSource(src: unknown): src is string {
  return typeof src === "string" && attachmentPath.test(src);
}

export interface ImageUploadOptions {
  docId: () => string;
  canUpload: () => boolean;
  onError: (error: unknown) => void;
}

async function insertUploadedImages(
  editor: Editor,
  options: ImageUploadOptions,
  files: File[],
  position: number,
): Promise<void> {
  if (!editor.isEditable || !options.canUpload()) return;
  const docId = options.docId();
  const mapPosition = ({ transaction }: { transaction: Transaction }) => {
    position = transaction.mapping.map(position);
  };
  const errors: unknown[] = [];
  editor.on("transaction", mapPosition);
  try {
    const results = await Promise.allSettled(files.map(async (file): Promise<JSONContent> => {
      const attachment = await uploadAttachment(docId, file);
      if (!isSafeImageSource(attachment.url)) throw new Error("The server returned an invalid image URL");
      return { type: "image", attrs: { src: attachment.url, alt: "", title: null } };
    }));
    const nodes: JSONContent[] = [];
    for (const result of results) {
      if (result.status === "fulfilled") nodes.push(result.value);
      else errors.push(result.reason);
    }
    if (nodes.length && !editor.isDestroyed && editor.isEditable && options.canUpload() &&
      !editor.commands.insertContentAt(position, nodes, { updateSelection: false })) {
      errors.push(new Error("Could not insert the uploaded images"));
    }
  } catch (error) {
    errors.push(error);
  } finally {
    editor.off("transaction", mapPosition);
  }
  if (errors.length === 1) options.onError(errors[0]);
  else if (errors.length > 1) options.onError(new AggregateError(errors, "Could not add some images"));
}

export function openImagePicker(editor: Editor, options: ImageUploadOptions): void {
  if (!editor.isEditable || !options.canUpload()) return;
  const input = document.createElement("input");
  input.type = "file";
  input.accept = "image/png,image/jpeg,image/webp,image/gif";
  input.multiple = true;
  input.addEventListener("change", () => {
    const files = Array.from(input.files ?? []);
    if (files.length && !editor.isDestroyed) {
      void insertUploadedImages(editor, options, files, editor.state.selection.from);
    }
  }, { once: true });
  input.click();
}

function imageLabel(attrs: Record<string, unknown>): string {
  const image = [attrs.alt, attrs.src].filter(Boolean).join(" · ");
  return attrs.href ? image + " → " + String(attrs.href) : image;
}

export const ParaphImage = Node.create<ImageUploadOptions>({
  name: "image",
  group: "inline",
  inline: true,
  atom: true,
  draggable: true,
  addOptions() {
    return {
      docId: () => "",
      canUpload: () => false,
      onError: (error) => console.error(error),
    };
  },
  addAttributes() {
    return {
      src: { default: null, rendered: false }, alt: { default: "", rendered: false }, title: { default: null, rendered: false },
      href: { default: null, rendered: false }, linkTitle: { default: null, rendered: false },
    };
  },
  parseHTML() {
    return [{
      tag: "img[src]",
      getAttrs: (element) => {
        const src = element.getAttribute("src");
        return isSafeImageSource(src) && {
          src,
          alt: element.getAttribute("alt") ?? "",
          title: element.getAttribute("title"),
        };
      },
    }];
  },
  renderHTML({ node, HTMLAttributes }) {
    const { src, alt, title, href } = node.attrs;
    if (!isSafeImageSource(src)) return ["span", HTMLAttributes, imageLabel(node.attrs)];
    return ["img", {
      ...HTMLAttributes,
      src,
      alt: typeof alt === "string" ? alt : "",
      ...(href ? { title: imageLabel(node.attrs) } : typeof title === "string" ? { title } : {}),
    }];
  },
  addNodeView() {
    if (!isNativeMobile()) return null;
    return ({ node }) => {
      const { src, alt, title } = node.attrs;
      const label = typeof alt === "string" ? alt : "";
      if (!isSafeImageSource(src)) {
        const dom = document.createElement("span");
        dom.textContent = imageLabel(node.attrs);
        return { dom };
      }

      const dom = document.createElement("img");
      dom.alt = label;
      if (node.attrs.href) dom.title = imageLabel(node.attrs);
      else if (typeof title === "string") dom.title = title;
      let destroyed = false;
      let objectUrl: string | null = null;
      void (async () => {
        try {
          const response = await apiFetch(src);
          const blob = await response.blob();
          if (!response.ok || !isUploadableImage(blob)) throw new Error("Unable to load document image");
          if (!destroyed) {
            objectUrl = URL.createObjectURL(blob);
            dom.src = objectUrl;
          }
        } catch (error) {
          if (!destroyed) console.error("Unable to load document image", error);
        }
      })();

      return {
        dom,
        destroy() {
          destroyed = true;
          if (objectUrl) URL.revokeObjectURL(objectUrl);
        },
      };
    };
  },
  addProseMirrorPlugins() {
    const options = this.options;
    const editor = this.editor;
    const upload = (files: FileList | undefined, position: number): boolean => {
      if (!files?.length || !editor.isEditable || !options.canUpload()) return false;
      const images = Array.from(files).filter(isUploadableImage);
      if (!images.length) return false;
      void insertUploadedImages(editor, options, images, position);
      return true;
    };
    return [new Plugin({
      props: {
        handlePaste(view, event) {
          return upload(event.clipboardData?.files, view.state.selection.from);
        },
        handleDrop(view, event, _slice, moved) {
          if (moved || !event.dataTransfer?.files.length) return false;
          const target = view.posAtCoords({ left: event.clientX, top: event.clientY });
          return target !== null && upload(event.dataTransfer.files, target.pos);
        },
      },
    })];
  },
});
