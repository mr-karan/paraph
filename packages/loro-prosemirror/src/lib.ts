import {
  type ContainerID,
  type Delta,
  isContainer,
  LoroDoc,
  type LoroEventBatch,
  LoroList,
  LoroMap,
  LoroText,
  type Value,
} from "./wasm";
import { type Attrs, Mark, Node, Schema } from "prosemirror-model";
import { type EditorState, TextSelection, type Transaction } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";
import { equalityDeep, simpleDiff } from "./diff";

export const ROOT_DOC_KEY = "doc";
export const ATTRIBUTES_KEY = "attributes";
export const CHILDREN_KEY = "children";
export const NODE_NAME_KEY = "nodeName";

export type LoroChildrenListType = LoroList;
export type LoroDocType = LoroDoc;
export type LoroNode = LoroMap;

export type LoroNodeMapping = Map<ContainerID, Node | Node[]>;

export const WEAK_NODE_TO_LORO_CONTAINER_MAPPING = new WeakMap<
  Node,
  ContainerID
>();

function isLoroNodeMap(value: unknown): value is LoroNode {
  return value instanceof LoroMap;
}

function toLoroValue(raw: unknown): Value {
  if (
    raw === null ||
    typeof raw === "string" ||
    typeof raw === "number" ||
    typeof raw === "boolean" ||
    raw instanceof Uint8Array
  ) {
    return raw;
  }
  if (Array.isArray(raw)) {
    return raw.map((item) => toLoroValue(item));
  }
  if (typeof raw === "object" && raw !== null) {
    const out: Record<string, Value> = {};
    for (const [k, v] of Object.entries(raw)) {
      if (v !== undefined) {
        out[k] = toLoroValue(v);
      }
    }
    return out;
  }
  return null;
}

export function pmMarkToLoroKey(mark: Mark): string {
  const name = mark.type.name;
  const id = mark.attrs["id"];
  if (
    (name === "suggestionInsert" || name === "suggestionDelete") &&
    typeof id === "string" &&
    id.length > 0
  ) {
    return `${name}:${id}`;
  }
  const markType = mark.attrs["markType"];
  if (
    name === "suggestionFormat" &&
    typeof id === "string" &&
    id.length > 0 &&
    typeof markType === "string" &&
    markType.length > 0
  ) {
    return `suggestionFormat:${id}:${markType}`;
  }
  return name;
}

function valueToAttrs(
  value: Value | Attrs | null | undefined,
): Record<string, unknown> | null {
  if (value === true) {
    return {};
  }
  if (
    value != null &&
    typeof value === "object" &&
    !Array.isArray(value) &&
    !(value instanceof Uint8Array)
  ) {
    return value as Record<string, unknown>;
  }
  return null;
}

export function loroKeyToPmMark(
  schema: Schema,
  rawKey: string,
  rawVal: Value | Attrs | null | undefined,
): Mark | null {
  if (rawVal === null || rawVal === false || rawVal === undefined) {
    return null;
  }

  if (rawKey.startsWith("suggestionInsert:")) {
    const sugId = rawKey.slice("suggestionInsert:".length);
    const markType = schema.marks["suggestionInsert"];
    if (!markType || sugId.length === 0) {
      return null;
    }
    const base = valueToAttrs(rawVal) ?? {};
    return markType.create({ ...base, id: base["id"] ?? sugId });
  }

  if (rawKey.startsWith("suggestionDelete:")) {
    const sugId = rawKey.slice("suggestionDelete:".length);
    const markType = schema.marks["suggestionDelete"];
    if (!markType || sugId.length === 0) {
      return null;
    }
    const base = valueToAttrs(rawVal) ?? {};
    return markType.create({ ...base, id: base["id"] ?? sugId });
  }

  if (rawKey.startsWith("suggestionFormat:")) {
    const rest = rawKey.slice("suggestionFormat:".length);
    const sep = rest.indexOf(":");
    const markType = schema.marks["suggestionFormat"];
    if (!markType || sep <= 0) {
      return null;
    }
    const sugId = rest.slice(0, sep);
    const targetMark = rest.slice(sep + 1);
    if (sugId.length === 0 || targetMark.length === 0) {
      return null;
    }
    const base = valueToAttrs(rawVal) ?? {};
    return markType.create({
      ...base,
      id: base["id"] ?? sugId,
      markType: base["markType"] ?? targetMark,
    });
  }

  const markType = schema.marks[rawKey];
  if (!markType) {
    return null;
  }
  const attrs = valueToAttrs(rawVal);
  return markType.create(attrs ?? undefined);
}

export function getContainerIdByNode(
  map: Map<ContainerID, Node | Node[]>,
  searchValue: Node,
): ContainerID | undefined {
  for (const [key, value] of map.entries()) {
    if (value === searchValue) {
      return key;
    }
  }
  return undefined;
}

export interface ResolvedLoroTextRange {
  containerId: ContainerID;
  startUtf16: number;
  endUtf16: number;
  textStartPmPos: number;
}

export function resolvePmRangeToLoroText(
  doc: LoroDocType,
  mapping: LoroNodeMapping,
  pmDoc: Node,
  rawFrom: number,
  rawTo: number,
): ResolvedLoroTextRange | null {
  const docSize = pmDoc.content.size;
  const from = Math.max(0, Math.min(docSize, Math.min(rawFrom, rawTo)));
  const to = Math.max(0, Math.min(docSize, Math.max(rawFrom, rawTo)));

  const $from = pmDoc.resolve(from);
  const $to = pmDoc.resolve(to);
  if (!$from.parent.isTextblock || !$from.sameParent($to)) {
    return null;
  }

  const parentNode = $from.parent;
  const loroId =
    WEAK_NODE_TO_LORO_CONTAINER_MAPPING.get(parentNode) ??
    getContainerIdByNode(mapping, parentNode);
  if (!loroId) {
    return null;
  }

  const container = doc.getContainerById(loroId);
  if (!(container instanceof LoroMap)) {
    return null;
  }
  const children = container.get(CHILDREN_KEY);
  if (!(children instanceof LoroList)) {
    return null;
  }

  const fromOffset = $from.parentOffset;
  const toOffset = $to.parentOffset;
  const blockContentStart = $from.start();

  if (children.length === 0) {
    // Defense-in-depth for empty textblocks lacking an initial LoroText child (e.g., older peers):
    // return the textblock's LoroMap ContainerID so paraph-core can lazily push a LoroText child.
    if (fromOffset === 0 && toOffset === 0) {
      return {
        containerId: loroId,
        startUtf16: 0,
        endUtf16: 0,
        textStartPmPos: blockContentStart,
      };
    }
    return null;
  }

  let childPmOffset = 0;
  for (let childIndex = 0; childIndex < children.length; childIndex += 1) {
    const child = children.get(childIndex);
    if (child instanceof LoroText) {
      const segStart = childPmOffset;
      const segEnd = childPmOffset + child.length;
      if (fromOffset >= segStart && toOffset <= segEnd) {
        return {
          containerId: child.id,
          startUtf16: fromOffset - segStart,
          endUtf16: toOffset - segStart,
          textStartPmPos: blockContentStart + segStart,
        };
      }
      childPmOffset = segEnd;
    } else {
      childPmOffset += 1;
    }
  }

  return null;
}

export interface TextBlockChange {
  from: number;
  oldEnd: number;
  newEnd: number;
}

function applyTextStep(
  root: LoroNode,
  doc: LoroDocType,
  mapping: LoroNodeMapping,
  tr: Transaction,
  index: number,
  before: Node,
  after: Node,
) {
  const changes: { oldFrom: number; oldTo: number; newFrom: number; newTo: number }[] = [];
  tr.steps[index]?.getMap().forEach((oldFrom, oldTo, newFrom, newTo) => {
    changes.push({ oldFrom, oldTo, newFrom, newTo });
  });
  const change = changes[0];
  if (!change || changes.length !== 1) return false;
  const { oldFrom, oldTo, newFrom, newTo } = change;
  const $newFrom = after.resolve(newFrom);
  if (!$newFrom.parent.isTextblock || !$newFrom.sameParent(after.resolve(newTo))) return false;
  const insert = after.textBetween(newFrom, newTo);
  if (insert.length !== newTo - newFrom) return false;

  const target = resolvePmRangeToLoroText(doc, mapping, before, oldFrom, oldTo);
  if (!target) return false;
  const text = doc.getContainerById(target.containerId);
  if (!(text instanceof LoroText)) return false;
  const removed = target.endUtf16 - target.startUtf16;
  if (text.toString().slice(target.startUtf16, target.endUtf16) !== insert) {
    if (removed > 0) text.delete(target.startUtf16, removed);
    if (insert) text.insert(target.startUtf16, insert);
  }

  // A replace confined to one top-level textblock leaves its siblings intact.
  const $oldFrom = before.resolve(oldFrom);
  if (tr.steps[index]?.toJSON().stepType !== "replace" ||
      $oldFrom.depth !== 1 || $newFrom.depth !== 1 ||
      !$oldFrom.parent.sameMarkup($newFrom.parent)) return false;
  const blockId = WEAK_NODE_TO_LORO_CONTAINER_MAPPING.get($oldFrom.parent);
  const block = getLoroMapChildren(root).get($oldFrom.index(0));
  if (!(block instanceof LoroMap) || block.id !== blockId) return false;
  updateLoroMap(block, $newFrom.parent, mapping);
  // The block is already synchronized. Record the new root so the final
  // reconciliation skips its unchanged siblings.
  const rootId = root.id;
  mapping.set(rootId, after);
  WEAK_NODE_TO_LORO_CONTAINER_MAPPING.set(after, rootId);
  return { from: $oldFrom.before(), oldEnd: $oldFrom.after(), newEnd: $newFrom.after() };
}

export function updateLoroToPmState(
  doc: LoroDocType,
  mapping: LoroNodeMapping,
  editorState: EditorState,
  containerId?: ContainerID,
  transactions: readonly Transaction[] = [],
): TextBlockChange | null {
  const node = editorState.doc;
  let map: LoroNode;
  if (containerId) {
    const found = doc.getContainerById(containerId);
    if (!isLoroNodeMap(found)) {
      throw new Error(`Expected LoroMap for container ${containerId}`);
    }
    map = found;
  } else {
    map = doc.getMap(ROOT_DOC_KEY);
  }

  let isInit = false;
  if (map.get(NODE_NAME_KEY) == null) {
    doc.commit("sys:init");
    isInit = true;
    map.set(NODE_NAME_KEY, node.type.name);
  }

  // Replay text steps at their exact offsets so equal substrings and disjoint
  // replacements preserve the identities of untouched characters.
  let singleChange: TextBlockChange | null = null;
  if (!isInit) {
    for (const tr of transactions) {
      tr.docs.forEach((before, index) => {
        const after = tr.docs[index + 1] ?? tr.doc;
        const change = applyTextStep(map, doc, mapping, tr, index, before, after);
        if (!change) {
          updateLoroMap(map, after, mapping);
        } else if (transactions.length === 1 && tr.steps.length === 1 && after === node) {
          singleChange = change;
        }
      });
    }
  }
  if (mapping.get(map.id) !== node) updateLoroMap(map, node, mapping);
  if (isInit) {
    doc.commit("sys:init");
  } else {
    doc.commit("loroSyncPlugin");
  }
  return singleChange;
}

export function getSuggestionBlock(value: unknown) {
  if (!value || typeof value !== "object" || !("id" in value) ||
      !("authorId" in value) || !("op" in value)) return null;
  const { id, authorId, op } = value;
  if (typeof id !== "string" || typeof authorId !== "string") return null;
  switch (op) {
    case "insert":
    case "split":
    case "delete":
    case "join":
    case "attr":
      return { id, authorId, op };
    default:
      return null;
  }
}

export function createNodeFromLoroObj(
  schema: Schema,
  obj: LoroNode,
  mapping: LoroNodeMapping,
): Node | null;
export function createNodeFromLoroObj(
  schema: Schema,
  obj: LoroText,
  mapping: LoroNodeMapping,
): Node[];
export function createNodeFromLoroObj(
  schema: Schema,
  obj: LoroNode | LoroText,
  mapping: LoroNodeMapping,
): Node | Node[] | null;
export function createNodeFromLoroObj(
  schema: Schema,
  obj: LoroNode | LoroText,
  mapping: LoroNodeMapping,
): Node | Node[] | null {
  const existing = mapping.get(obj.id);
  if (existing != null) {
    return existing;
  }

  let retval: Node | Node[] | null = null;

  if (obj instanceof LoroMap) {
    const attributes = getLoroMapAttributes(obj);
    const children = getLoroMapChildren(obj);

    const nodeName = obj.get(NODE_NAME_KEY);
    if (nodeName == null || typeof nodeName !== "string") {
      return null;
    }

    const mappedChildren: Node[] = [];
    for (const child of children.toArray()) {
      if (child instanceof LoroText) {
        const textNodes = createNodeFromLoroObj(schema, child, mapping);
        mappedChildren.push(...textNodes);
      } else if (isLoroNodeMap(child)) {
        const childNode = createNodeFromLoroObj(schema, child, mapping);
        if (childNode !== null) {
          mappedChildren.push(childNode);
        }
      }
    }

    try {
      const rawAttrs = attributes.toJSON();
      retval = schema.node(nodeName, rawAttrs, mappedChildren);
      WEAK_NODE_TO_LORO_CONTAINER_MAPPING.set(retval, obj.id);
    } catch (err) {
      console.error("Failed to materialize ProseMirror node from LoroMap:", err);
    }
  } else if (obj instanceof LoroText) {
    const textNodes: Node[] = [];
    for (const delta of obj.toDelta()) {
      if (delta.insert == null || delta.insert.length === 0) {
        continue;
      }

      try {
        const marks: Mark[] = [];
        for (const [markKey, markVal] of Object.entries(delta.attributes ?? {})) {
          const pmMark = loroKeyToPmMark(schema, markKey, markVal);
          if (pmMark !== null) {
            marks.push(pmMark);
          }
        }
        textNodes.push(schema.text(delta.insert, marks));
      } catch (err) {
        console.error("Failed to materialize ProseMirror text from LoroText:", err);
      }
    }
    retval = textNodes;
  }

  if (retval != null) {
    if (!Array.isArray(retval)) {
      WEAK_NODE_TO_LORO_CONTAINER_MAPPING.set(retval, obj.id);
    }
    mapping.set(obj.id, retval);
  } else {
    mapping.delete(obj.id);
  }

  return retval;
}

export function createLoroChild(
  parentList: LoroChildrenListType,
  pos: number | null,
  nodeOrNodeList: Node | Node[],
  mapping: LoroNodeMapping,
): LoroText | LoroNode {
  return Array.isArray(nodeOrNodeList)
    ? createLoroText(parentList, pos, nodeOrNodeList, mapping)
    : createLoroMap(parentList, pos, nodeOrNodeList, mapping);
}

export function createLoroText(
  parentList: LoroChildrenListType,
  pos: number | null,
  nodes: Node[],
  mapping: LoroNodeMapping,
): LoroText {
  const obj = parentList.insertText(pos ?? parentList.length);

  const delta: Delta<string>[] = nodes.map((node) => ({
    insert: node.text ?? "",
    attributes: nodeMarksToAttributes(node.marks),
  }));
  if (delta.length > 0) {
    obj.applyDeltaJson(JSON.stringify(delta));
  }

  mapping.set(obj.id, nodes);
  return obj;
}

export function updateLoroText(
  obj: LoroText,
  nodes: Node[],
  mapping: LoroNodeMapping,
): void {
  mapping.set(obj.id, nodes);

  const content = nodes.map((p) => ({
    insert: p.text ?? "",
    attributes: nodeMarksToAttributes(p.marks),
  }));
  const { insert, remove, index } = simpleDiff(
    obj.toString(),
    content.map((c) => c.insert).join(""),
  );
  if (remove > 0) {
    obj.delete(index, remove);
  }
  if (insert.length > 0) {
    obj.insert(index, insert);
  }

  const styles = diffTextStyles(obj.toDelta(), content);
  if (styles != null) {
    obj.applyDeltaJson(JSON.stringify(styles));
  }
}

function diffTextStyles(
  current: Delta<string>[],
  content: { insert: string; attributes: Record<string, Value> }[],
): Delta<string>[] | null {
  const styles: Delta<string>[] = [];
  let i = 0;
  let iUsed = 0;
  let j = 0;
  let jUsed = 0;

  while (i < current.length && j < content.length) {
    const currentRun = current[i];
    const contentRun = content[j];
    if (!currentRun || !contentRun) {
      break;
    }
    if (currentRun.insert == null) {
      i += 1;
      continue;
    }

    const length = Math.min(
      currentRun.insert.length - iUsed,
      contentRun.insert.length - jUsed,
    );
    if (length > 0) {
      const patch = attributesPatch(
        currentRun.attributes ?? {},
        contentRun.attributes,
      );
      styles.push(
        patch != null
          ? { retain: length, attributes: patch }
          : { retain: length },
      );
    }

    iUsed += length;
    if (iUsed === currentRun.insert.length) {
      i += 1;
      iUsed = 0;
    }
    jUsed += length;
    if (jUsed === contentRun.insert.length) {
      j += 1;
      jUsed = 0;
    }
  }

  while (
    styles.length > 0 &&
    styles[styles.length - 1]?.attributes == null
  ) {
    styles.pop();
  }
  return styles.length > 0 ? styles : null;
}

function normalizeMarkAttrMap(val: unknown): Record<string, unknown> | null {
  if (val === true) {
    return {};
  }
  if (
    val !== null &&
    typeof val === "object" &&
    !Array.isArray(val) &&
    !(val instanceof Uint8Array)
  ) {
    const cleaned: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(val)) {
      if (v !== null && v !== undefined) {
        cleaned[k] = v;
      }
    }
    return cleaned;
  }
  return null;
}

function attributesPatch(
  current: Record<string, Value>,
  wanted: Record<string, Value>,
): Record<string, Value> | null {
  let patch: Record<string, Value> | null = null;
  for (const [key, attrs] of Object.entries(wanted)) {
    const curNorm = normalizeMarkAttrMap(current[key]);
    const wantNorm = normalizeMarkAttrMap(attrs);
    const same =
      curNorm !== null && wantNorm !== null
        ? equalityDeep(curNorm, wantNorm)
        : equalityDeep(current[key], attrs);
    if (!same) {
      patch = patch ?? {};
      patch[key] = attrs;
    }
  }
  for (const key of Object.keys(current)) {
    if (!(key in wanted) && current[key] != null && current[key] !== false) {
      patch = patch ?? {};
      patch[key] = null;
    }
  }
  return patch;
}

function nodeMarksToAttributes(marks: readonly Mark[]): Record<string, Value> {
  const pattrs: Record<string, Value> = {};
  for (const mark of marks) {
    const key = pmMarkToLoroKey(mark);
    pattrs[key] = toLoroValue(mark.attrs);
  }
  return pattrs;
}

function eqLoroTextNodes(obj: LoroText, nodes: Node[]): boolean {
  const delta = obj.toDelta();
  if (delta.length !== nodes.length) {
    return false;
  }
  for (let i = 0; i < delta.length; i += 1) {
    const d = delta[i];
    const n = nodes[i];
    if (!d || !n || d.insert !== n.text) {
      return false;
    }
    const rawAttrs = d.attributes ?? {};
    const activeKeys = Object.keys(rawAttrs).filter(
      (k) => rawAttrs[k] !== null && rawAttrs[k] !== false && rawAttrs[k] !== undefined,
    );
    if (activeKeys.length !== n.marks.length) {
      return false;
    }
    for (const mark of n.marks) {
      const key = pmMarkToLoroKey(mark);
      const curNorm = normalizeMarkAttrMap(rawAttrs[key]);
      const markNorm = normalizeMarkAttrMap(mark.attrs);
      if (curNorm === null || markNorm === null || !equalityDeep(curNorm, markNorm)) {
        return false;
      }
    }
  }
  return true;
}

function eqLoroObjNode(obj: unknown, node: Node | Node[]): boolean {
  if (isLoroNodeMap(obj)) {
    if (Array.isArray(node) || !eqNodeName(obj, node)) {
      return false;
    }

    const loroChildren = getLoroMapChildren(obj);
    const normalizedContent = normalizeNodeContent(node);
    const isEmptyTextblock = node.isTextblock && node.content.size === 0;
    const isLegacyEmptyTextblock = isEmptyTextblock && loroChildren.length === 0;
    if (!isLegacyEmptyTextblock && loroChildren.length !== normalizedContent.length) {
      return false;
    }
    const rawAttrs = getLoroMapAttributes(obj).toJSON();
    if (!eqAttrs(rawAttrs, node.attrs)) {
      return false;
    }
    if (isLegacyEmptyTextblock) {
      return true;
    }
    for (let i = 0; i < normalizedContent.length; i += 1) {
      const childNode = normalizedContent[i];
      const childLoro = loroChildren.get(i);
      if (!childNode || childLoro === undefined || !eqLoroObjNode(childLoro, childNode)) {
        return false;
      }
    }
    return true;
  }

  return (
    obj instanceof LoroText && Array.isArray(node) && eqLoroTextNodes(obj, node)
  );
}

function eqAttrs(
  attrs1: Record<string, unknown>,
  attrs2: Record<string, unknown>,
): boolean {
  const keys1 = Object.keys(attrs1).filter(
    (k) => attrs1[k] !== null && attrs1[k] !== undefined,
  );
  const keys2 = Object.keys(attrs2).filter(
    (k) => attrs2[k] !== null && attrs2[k] !== undefined,
  );
  if (keys1.length !== keys2.length) {
    return false;
  }
  for (const key of keys1) {
    if (!equalityDeep(attrs1[key], attrs2[key])) {
      return false;
    }
  }
  return true;
}

function eqNodeName(obj: LoroMap, node: Node | Node[]): boolean {
  return !Array.isArray(node) && obj.get(NODE_NAME_KEY) === node.type.name;
}

function eqMappedNode(
  mapped: Node | Node[] | undefined,
  node: Node | Node[] | undefined,
): boolean {
  if (mapped === node) {
    return true;
  }
  if (!Array.isArray(mapped) && !Array.isArray(node) && node) {
    return mapped?.eq(node) ?? false;
  }
  if (Array.isArray(mapped) && Array.isArray(node)) {
    if (mapped.length !== node.length) {
      return false;
    }
    for (let i = 0; i < mapped.length; i += 1) {
      const m = mapped[i];
      const n = node[i];
      if (!m || !n || !n.eq(m)) {
        return false;
      }
    }
    return true;
  }
  return false;
}

function normalizeNodeContent(node: Node): (Node | Node[])[] {
  const res: (Node | Node[])[] = [];
  let textNodes: Node[] | null = null;

  node.content.forEach((child) => {
    if (child.isText) {
      if (textNodes == null) {
        textNodes = [];
        res.push(textNodes);
      }
      textNodes.push(child);
    } else {
      res.push(child);
      textNodes = null;
    }
  });

  // Match init_empty_doc: every empty textblock owns an initial empty LoroText.
  if (node.isTextblock && res.length === 0) {
    res.push([]);
  }

  return res;
}

function computeChildEqualityFactor(
  obj: LoroNode,
  node: Node,
  mapping: LoroNodeMapping,
): {
  factor: number;
  foundMappedChild: boolean;
} {
  const loroChildren = getLoroMapChildren(obj);
  const loroChildLength = loroChildren.length;

  const nodeChildren = normalizeNodeContent(node);
  const nodeChildLength = nodeChildren.length;

  const minLength = Math.min(loroChildLength, nodeChildLength);
  let left = 0;
  let right = 0;
  let foundMappedChild = false;

  for (; left < minLength; left += 1) {
    const leftLoro = loroChildren.get(left);
    const leftNode = nodeChildren[left];
    if (
      eqMappedNode(
        leftLoro != null && isContainer(leftLoro)
          ? mapping.get(leftLoro.id)
          : undefined,
        leftNode,
      )
    ) {
      foundMappedChild = true;
    } else if (
      leftLoro == null ||
      leftNode == null ||
      !eqLoroObjNode(leftLoro, leftNode)
    ) {
      break;
    }
  }

  for (; left + right < minLength; right += 1) {
    const rightLoro = loroChildren.get(loroChildLength - right - 1);
    const rightNode = nodeChildren[nodeChildLength - right - 1];
    if (
      eqMappedNode(
        rightLoro != null && isContainer(rightLoro)
          ? mapping.get(rightLoro.id)
          : undefined,
        rightNode,
      )
    ) {
      foundMappedChild = true;
    } else if (
      rightLoro == null ||
      rightNode == null ||
      !eqLoroObjNode(rightLoro, rightNode)
    ) {
      break;
    }
  }

  return {
    factor: left + right,
    foundMappedChild,
  };
}

export function createLoroMap(
  parentList: LoroChildrenListType,
  pos: number | null,
  node: Node,
  mapping: LoroNodeMapping,
): LoroNode {
  const obj = parentList.insertMap(pos ?? parentList.length);

  obj.set(NODE_NAME_KEY, node.type.name);

  const attrs = getLoroMapAttributes(obj);
  for (const [key, value] of Object.entries(node.attrs)) {
    if (value !== null && value !== undefined) {
      attrs.set(key, toLoroValue(value));
    }
  }

  const children = getLoroMapChildren(obj);
  normalizeNodeContent(node).forEach((child) => {
    createLoroChild(children, null, child, mapping);
  });

  WEAK_NODE_TO_LORO_CONTAINER_MAPPING.set(node, obj.id);
  mapping.set(obj.id, node);
  return obj;
}

export function updateLoroMap(
  obj: LoroNode,
  node: Node,
  mapping: LoroNodeMapping,
): void {
  mapping.set(obj.id, node);
  WEAK_NODE_TO_LORO_CONTAINER_MAPPING.set(node, obj.id);

  if (!eqNodeName(obj, node)) {
    throw new Error("node name mismatch");
  }

  updateLoroMapAttributes(obj, node);
  updateLoroMapChildren(obj, node, mapping);
}

export function getLoroMapAttributes(
  obj: LoroNode,
): LoroMap {
  return obj.getOrCreateMap(ATTRIBUTES_KEY);
}

export function updateLoroMapAttributes(obj: LoroNode, node: Node): void {
  const attrs = getLoroMapAttributes(obj);
  const keys = new Set(attrs.keys());

  const pAttrs = node.attrs;
  for (const [key, value] of Object.entries(pAttrs)) {
    if (value !== null && value !== undefined) {
      if (!equalityDeep(attrs.get(key), value)) {
        attrs.set(key, toLoroValue(value));
      }
    } else {
      attrs.delete(key);
    }
    keys.delete(key);
  }

  for (const key of keys) {
    attrs.delete(key);
  }
}

export function getLoroMapChildren(obj: LoroNode): LoroChildrenListType {
  return obj.getOrCreateList(CHILDREN_KEY);
}

export function updateLoroMapChildren(
  obj: LoroNode,
  node: Node,
  mapping: LoroNodeMapping,
): void {
  const loroChildren = getLoroMapChildren(obj);
  const loroChildLength = loroChildren.length;

  const nodeChildren = normalizeNodeContent(node);
  const nodeChildLength = nodeChildren.length;

  const minLength = Math.min(nodeChildLength, loroChildLength);
  let left = 0;
  let right = 0;

  for (; left < minLength; left += 1) {
    const leftLoro = loroChildren.get(left);
    const leftNode = nodeChildren[left];
    if (leftLoro == null || leftNode == null) {
      break;
    }

    if (isContainer(leftLoro) && mapping.get(leftLoro.id) !== leftNode) {
      if (
        eqMappedNode(mapping.get(leftLoro.id), leftNode) ||
        eqLoroObjNode(leftLoro, leftNode)
      ) {
        if (!Array.isArray(leftNode) && isLoroNodeMap(leftLoro)) {
          updateLoroMap(leftLoro, leftNode, mapping);
        } else if (Array.isArray(leftNode) && leftLoro instanceof LoroText) {
          mapping.set(leftLoro.id, leftNode);
        }
      } else {
        break;
      }
    }
  }

  for (; right + left < minLength; right += 1) {
    const rightLoro = loroChildren.get(loroChildLength - right - 1);
    const rightNode = nodeChildren[nodeChildLength - right - 1];
    if (rightLoro == null || rightNode == null) {
      break;
    }

    if (isContainer(rightLoro) && mapping.get(rightLoro.id) !== rightNode) {
      if (
        eqMappedNode(mapping.get(rightLoro.id), rightNode) ||
        eqLoroObjNode(rightLoro, rightNode)
      ) {
        if (!Array.isArray(rightNode) && isLoroNodeMap(rightLoro)) {
          updateLoroMap(rightLoro, rightNode, mapping);
        } else if (Array.isArray(rightNode) && rightLoro instanceof LoroText) {
          mapping.set(rightLoro.id, rightNode);
        }
      } else {
        break;
      }
    }
  }

  while (
    loroChildLength - left - right > 0 &&
    nodeChildLength - left - right > 0
  ) {
    const leftLoro = loroChildren.get(left);
    const leftNode = nodeChildren[left];
    const rightLoro = loroChildren.get(loroChildLength - right - 1);
    const rightNode = nodeChildren[nodeChildLength - right - 1];

    if (!leftNode || !rightNode) {
      break;
    }

    if (leftLoro instanceof LoroText && Array.isArray(leftNode)) {
      if (!eqLoroTextNodes(leftLoro, leftNode)) {
        updateLoroText(leftLoro, leftNode, mapping);
      } else {
        mapping.set(leftLoro.id, leftNode);
      }
      left += 1;
    } else if (rightLoro instanceof LoroText && Array.isArray(rightNode)) {
      if (!eqLoroTextNodes(rightLoro, rightNode)) {
        updateLoroText(rightLoro, rightNode, mapping);
      } else {
        mapping.set(rightLoro.id, rightNode);
      }
      right += 1;
    } else {
      let updateLeft =
        isLoroNodeMap(leftLoro) &&
        !Array.isArray(leftNode) &&
        eqNodeName(leftLoro, leftNode);
      let updateRight =
        isLoroNodeMap(rightLoro) &&
        !Array.isArray(rightNode) &&
        eqNodeName(rightLoro, rightNode);

      if (
        updateLeft &&
        updateRight &&
        isLoroNodeMap(leftLoro) &&
        !Array.isArray(leftNode) &&
        isLoroNodeMap(rightLoro) &&
        !Array.isArray(rightNode)
      ) {
        const leftEquality = computeChildEqualityFactor(
          leftLoro,
          leftNode,
          mapping,
        );
        const rightEquality = computeChildEqualityFactor(
          rightLoro,
          rightNode,
          mapping,
        );

        if (leftEquality.foundMappedChild && !rightEquality.foundMappedChild) {
          updateRight = false;
        } else if (
          rightEquality.foundMappedChild &&
          !leftEquality.foundMappedChild
        ) {
          updateLeft = false;
        } else if (leftEquality.factor < rightEquality.factor) {
          updateLeft = false;
        } else {
          updateRight = false;
        }
      }

      if (updateLeft && isLoroNodeMap(leftLoro) && !Array.isArray(leftNode)) {
        updateLoroMap(leftLoro, leftNode, mapping);
        left += 1;
      } else if (
        updateRight &&
        isLoroNodeMap(rightLoro) &&
        !Array.isArray(rightNode)
      ) {
        updateLoroMap(rightLoro, rightNode, mapping);
        right += 1;
      } else {
        const child = loroChildren.get(left);
        pruneLoroSubtreeFromMapping(child, mapping);
        loroChildren.delete(left, 1);
        createLoroChild(loroChildren, left, leftNode, mapping);
        left += 1;
      }
    }
  }

  const loroDelLength = loroChildLength - left - right;
  const firstChild = loroChildren.get(0);
  if (
    loroChildLength === 1 &&
    nodeChildLength === 0 &&
    firstChild instanceof LoroText
  ) {
    mapping.delete(firstChild.id);
    if (firstChild.length > 0) {
      firstChild.delete(0, firstChild.length);
    }
  } else if (loroDelLength > 0) {
    loroChildren
      .toArray()
      .slice(left, left + loroDelLength)
      .forEach((item) => {
        pruneLoroSubtreeFromMapping(item, mapping);
      });
    loroChildren.delete(left, loroDelLength);
  }

  if (left + right < nodeChildLength) {
    nodeChildren
      .slice(left, nodeChildLength - right)
      .forEach((nodeChild, i) => {
        createLoroChild(loroChildren, left + i, nodeChild, mapping);
      });
  }
}

function pruneLoroSubtreeFromMapping(
  container: unknown,
  mapping: LoroNodeMapping,
): void {
  if (container == null || !isContainer(container)) {
    return;
  }
  mapping.delete(container.id);
  if (container instanceof LoroMap) {
    const children = container.get(CHILDREN_KEY);
    if (children instanceof LoroList) {
      pruneLoroSubtreeFromMapping(children, mapping);
    }
  } else if (container instanceof LoroList) {
    for (const item of container.toArray()) {
      pruneLoroSubtreeFromMapping(item, mapping);
    }
  }
}

function collectReachableContainerIds(
  node: LoroNode,
  reachable: Set<ContainerID>,
): void {
  reachable.add(node.id);
  const children = node.get(CHILDREN_KEY);
  if (!(children instanceof LoroList)) {
    return;
  }
  for (const child of children.toArray()) {
    if (child instanceof LoroText) {
      reachable.add(child.id);
    } else if (isLoroNodeMap(child)) {
      collectReachableContainerIds(child, reachable);
    }
  }
}

export function clearChangedNodes(
  doc: LoroDocType,
  event: LoroEventBatch,
  mapping: LoroNodeMapping,
  containerId?: ContainerID,
): void {
  let sawListDeletion = false;
  for (const e of event.events) {
    if (e.listDeletion) {
      sawListDeletion = true;
    }
    for (const id of e.path) {
      mapping.delete(id);
    }
  }

  if (sawListDeletion) {
    const rootContainer = containerId
      ? doc.getContainerById(containerId)
      : doc.getMap(ROOT_DOC_KEY);
    if (isLoroNodeMap(rootContainer)) {
      const reachable = new Set<ContainerID>();
      collectReachableContainerIds(rootContainer, reachable);
      for (const id of mapping.keys()) {
        if (!reachable.has(id)) {
          mapping.delete(id);
        }
      }
    }
  }
}

export function safeSetSelection(
  view: EditorView,
  anchor: number,
  head?: number,
): void {
  const doc = view.state.doc;
  const docSize = doc.content.size;
  const clampedAnchor = Math.max(0, Math.min(docSize, anchor));
  const clampedHead =
    head != null ? Math.max(0, Math.min(docSize, head)) : clampedAnchor;

  const $anchor = doc.resolve(clampedAnchor);
  const $head = doc.resolve(clampedHead);
  const selection = TextSelection.between($anchor, $head);
  view.dispatch(view.state.tr.setSelection(selection));
}
