use std::sync::{Arc, Mutex};

use loro::awareness::{EphemeralEventTrigger, EphemeralStore as InnerEphemeralStore};
use loro::cursor::{Cursor as InnerCursor, PosType, Side};
use loro::event::{Diff, DiffEvent, ListDiffItem, Subscriber};
use loro::{
    CommitOptions, Container as InnerContainer, ContainerID, ContainerTrait, EventTriggerKind,
    ExpandType, ExportMode, LoroDoc as InnerDoc, LoroList as InnerList, LoroMap as InnerMap,
    LoroText as InnerText, LoroValue, StyleConfig, StyleConfigMap,
    Subscription as InnerSubscription, TextDelta, ValueOrContainer,
    VersionVector as InnerVersionVector,
};
use serde::Serialize;
use wasm_bindgen::prelude::*;

use super::value::{from_js, js_error, object, parse_json, to_js};

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = r#"
export type ContainerID = string & { readonly __containerId: unique symbol };
export type Container = LoroMap | LoroList | LoroText;
export type CursorSide = -1 | 0 | 1;
export type Value = null | boolean | number | string | Uint8Array | Value[] | { [key: string]: Value };
export type Delta<T> = (
    { insert: T; retain?: never; delete?: never } |
    { retain: number; insert?: never; delete?: never } |
    { delete: number; insert?: never; retain?: never }
) & { attributes?: Record<string, Value> | null };
export interface LoroEventBatch {
    by: "local" | "import" | "checkout";
    origin: string;
    events: { path: ContainerID[]; listDeletion: boolean }[];
}
export interface EphemeralEvent {
    by: "local" | "import" | "timeout";
    changed: string[];
}
"#;

#[wasm_bindgen]
extern "C" {
    #[derive(Clone)]
    pub type Function;

    #[wasm_bindgen(method, catch, js_name = call)]
    fn call1(this: &Function, receiver: &JsValue, arg: &JsValue) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(js_namespace = console, js_name = error)]
    fn console_error(value: &JsValue);
}

#[wasm_bindgen]
pub struct Subscription {
    inner: Mutex<Option<InnerSubscription>>,
}

impl From<InnerSubscription> for Subscription {
    fn from(inner: InnerSubscription) -> Self {
        Self {
            inner: Mutex::new(Some(inner)),
        }
    }
}

#[wasm_bindgen]
impl Subscription {
    pub fn unsubscribe(&self) {
        if let Some(inner) = self.inner.lock().unwrap().take() {
            inner.unsubscribe();
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    path: Vec<String>,
    list_deletion: bool,
}

#[derive(Serialize)]
struct EventBatch<'a> {
    by: &'static str,
    origin: &'a str,
    events: Vec<Change>,
}

#[derive(Clone, Default)]
struct DocumentEvents(Arc<Mutex<Vec<(Function, JsValue)>>>);

impl DocumentEvents {
    fn push(&self, listener: &Function, argument: JsValue) {
        self.0.lock().unwrap().push((listener.clone(), argument));
    }

    fn deliver(&self) {
        let pending = std::mem::take(&mut *self.0.lock().unwrap());
        let mut first_err: Option<JsValue> = None;
        for (listener, argument) in pending {
            if let Err(err) = listener.call1(&JsValue::UNDEFINED, &argument) {
                if first_err.is_none() {
                    first_err = Some(err);
                } else {
                    console_error(&err);
                }
            }
        }
        if let Some(err) = first_err {
            wasm_bindgen::throw_val(err);
        }
    }
}

fn event_subscriber(listener: Function, queue: DocumentEvents) -> Subscriber {
    Arc::new(move |event: DiffEvent| {
        let by = match event.triggered_by {
            EventTriggerKind::Local => "local",
            EventTriggerKind::Import => "import",
            EventTriggerKind::Checkout => "checkout",
        };
        let events = event
            .events
            .into_iter()
            .map(|event| Change {
                path: event.path.iter().map(|(id, _)| id.to_string()).collect(),
                list_deletion: matches!(event.diff, Diff::List(items)
                if items.iter().any(|item| matches!(item, ListDiffItem::Delete { .. }))),
            })
            .collect();
        let batch = EventBatch {
            by,
            origin: event.origin,
            events,
        };
        let json = serde_json::to_string(&batch).expect("event batches are serializable");
        queue.push(&listener, parse_json(&json));
    })
}

fn container_to_js(container: InnerContainer) -> JsValue {
    match container {
        InnerContainer::Map(map) => LoroMap(map).into(),
        InnerContainer::List(list) => LoroList(list).into(),
        InnerContainer::Text(text) => LoroText(text).into(),
        _ => JsValue::UNDEFINED,
    }
}

fn value_or_container_to_js(value: Option<ValueOrContainer>) -> JsValue {
    match value {
        Some(ValueOrContainer::Value(value)) => to_js(&value),
        Some(ValueOrContainer::Container(container)) => container_to_js(container),
        None => JsValue::UNDEFINED,
    }
}

fn parent(container: &impl ContainerTrait) -> JsValue {
    let Some(doc) = container.doc() else {
        return JsValue::UNDEFINED;
    };
    let Some(path) = doc.get_path_to_container(&container.id()) else {
        return JsValue::UNDEFINED;
    };
    path.iter()
        .rev()
        .nth(1)
        .and_then(|(id, _)| doc.get_container(id.clone()))
        .map_or(JsValue::UNDEFINED, container_to_js)
}

#[wasm_bindgen]
pub struct LoroDoc {
    pub(super) inner: InnerDoc,
    events: DocumentEvents,
}

impl LoroDoc {
    pub(super) fn with_events<T>(&self, operation: impl FnOnce(&InnerDoc) -> T) -> T {
        let result = operation(&self.inner);
        // A subscriber can read containers while handling the event. Loro must
        // finish importing or committing before we call it.
        self.events.deliver();
        result
    }
}

#[wasm_bindgen]
impl LoroDoc {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        let doc = InnerDoc::new();
        crate::schema::configure_loro_styles(&doc);
        Self {
            inner: doc,
            events: DocumentEvents::default(),
        }
    }

    #[wasm_bindgen(getter, js_name = peerIdStr)]
    pub fn peer_id_str(&self) -> String {
        self.inner.peer_id().to_string()
    }

    #[wasm_bindgen(js_name = setPeerId)]
    pub fn set_peer_id(&self, peer_id: &str) -> Result<(), JsValue> {
        let peer_id = peer_id.parse().map_err(js_error)?;
        self.with_events(|doc| doc.set_peer_id(peer_id))
            .map_err(js_error)
    }

    #[wasm_bindgen(js_name = configTextStyles)]
    pub fn config_text_styles(&self, styles_json: &str) -> Result<(), JsValue> {
        let styles: std::collections::HashMap<String, String> =
            serde_json::from_str(styles_json).map_err(js_error)?;
        let mut config = StyleConfigMap::new();
        for (mark, expand) in styles {
            if mark.contains(':') {
                return Err(js_error(format!(
                    "Mark style key must not contain ':': {mark}"
                )));
            }
            let expand = ExpandType::try_from_str(&expand)
                .ok_or_else(|| js_error(format!("Invalid mark expansion: {expand}")))?;
            config.insert(mark.into(), StyleConfig { expand });
        }
        self.inner.config_text_style(config);
        Ok(())
    }

    #[wasm_bindgen(js_name = getMap)]
    pub fn get_map(&self, name: &str) -> LoroMap {
        LoroMap(self.inner.get_map(name))
    }

    #[wasm_bindgen(js_name = getContainerById, unchecked_return_type = "Container | undefined")]
    pub fn get_container_by_id(&self, id: &str) -> Result<JsValue, JsValue> {
        let id = ContainerID::try_from(id)
            .map_err(|_| js_error(format!("Invalid container ID: {id}")))?;
        Ok(self
            .inner
            .get_container(id)
            .map_or(JsValue::UNDEFINED, container_to_js))
    }

    #[wasm_bindgen(js_name = isContainerReachable)]
    pub fn is_container_reachable(&self, id: &str) -> bool {
        let Ok(id) = ContainerID::try_from(id) else {
            return false;
        };
        let root = self.inner.get_map("doc").id();
        self.inner
            .get_path_to_container(&id)
            .and_then(|path| path.into_iter().next())
            .is_some_and(|(ancestor, _)| ancestor == root)
    }

    #[wasm_bindgen(js_name = import)]
    pub fn import(&self, bytes: &[u8]) -> Result<(), JsValue> {
        self.with_events(|doc| doc.import(bytes))
            .map(|_| ())
            .map_err(js_error)
    }

    #[wasm_bindgen(js_name = exportSnapshot)]
    pub fn export_snapshot(&self) -> Result<Vec<u8>, JsValue> {
        self.with_events(|doc| doc.export(ExportMode::Snapshot))
            .map_err(js_error)
    }

    #[wasm_bindgen(js_name = exportUpdates)]
    pub fn export_updates(&self, from: &VersionVector) -> Result<Vec<u8>, JsValue> {
        self.with_events(|doc| doc.export(ExportMode::updates(&from.0)))
            .map_err(js_error)
    }

    #[wasm_bindgen(js_name = frontiersHash)]
    pub fn frontiers_hash(&self) -> String {
        crate::frontiers_hash(&self.inner)
    }

    #[wasm_bindgen(js_name = oplogVersion)]
    pub fn oplog_version(&self) -> VersionVector {
        VersionVector(self.inner.oplog_vv())
    }

    pub fn commit(&self, origin: Option<String>) {
        self.with_events(|doc| match origin {
            Some(origin) => doc.commit_with(CommitOptions::new().origin(&origin)),
            None => doc.commit(),
        });
    }

    pub fn subscribe(
        &self,
        #[wasm_bindgen(unchecked_param_type = "(event: LoroEventBatch) => void")]
        listener: Function,
        #[wasm_bindgen(unchecked_optional_param_type = "ContainerID")] container_id: Option<String>,
    ) -> Result<Subscription, JsValue> {
        let listener = event_subscriber(listener, self.events.clone());
        let subscription = if let Some(id) = container_id {
            let id = ContainerID::try_from(id.as_str())
                .map_err(|_| js_error(format!("Invalid container ID: {id}")))?;
            self.inner.subscribe(&id, listener)
        } else {
            self.inner.subscribe_root(listener)
        };
        Ok(subscription.into())
    }

    #[wasm_bindgen(js_name = subscribeLocalUpdates)]
    pub fn subscribe_local_updates(
        &self,
        #[wasm_bindgen(unchecked_param_type = "(bytes: Uint8Array) => void")] listener: Function,
    ) -> Subscription {
        let events = self.events.clone();
        self.inner
            .subscribe_local_update(Box::new(move |bytes| {
                events.push(&listener, bytes.clone().into());
                true
            }))
            .into()
    }

    #[wasm_bindgen(js_name = getCursorPos)]
    pub fn get_cursor_pos(&self, cursor: &Cursor) -> Result<CursorPosition, JsValue> {
        let result = self
            .with_events(|doc| doc.get_cursor_pos(&cursor.0))
            .map_err(js_error)?;
        let mut position = CursorPosition {
            offset: result.current.pos,
            side: result.current.side,
            update: result.update.map(Cursor),
        };
        if let Some(InnerContainer::Text(text)) =
            self.inner.get_container(cursor.0.container.clone())
        {
            let mut index = text
                .convert_pos(position.offset, PosType::Event, PosType::Unicode)
                .ok_or_else(|| js_error("Invalid text cursor position"))?;
            if position.update.is_none() && cursor.0.id.is_some() && cursor.0.side == Side::Left {
                index += 1;
            }
            position.offset = text
                .convert_pos(index, PosType::Unicode, PosType::Utf16)
                .ok_or_else(|| js_error("Invalid text cursor position"))?;
            if position.update.is_some() {
                position.update = text_boundary_cursor(&text, index, cursor.0.side);
                position.side = cursor.0.side;
            }
        }
        Ok(position)
    }
}

#[wasm_bindgen]
pub struct LoroMap(InnerMap);

#[wasm_bindgen]
impl LoroMap {
    #[wasm_bindgen(getter, unchecked_return_type = "ContainerID")]
    pub fn id(&self) -> String {
        self.0.id().to_string()
    }

    #[wasm_bindgen(getter)]
    pub fn size(&self) -> usize {
        self.0.len()
    }

    #[wasm_bindgen(unchecked_return_type = "Value | Container | undefined")]
    pub fn get(&self, key: &str) -> JsValue {
        value_or_container_to_js(self.0.get(key))
    }

    pub fn set(
        &self,
        key: &str,
        #[wasm_bindgen(unchecked_param_type = "Value")] value: JsValue,
    ) -> Result<(), JsValue> {
        self.0.insert(key, from_js(&value)?).map_err(js_error)
    }

    pub fn delete(&self, key: &str) -> Result<(), JsValue> {
        self.0.delete(key).map_err(js_error)
    }

    #[wasm_bindgen(js_name = getOrCreateMap)]
    pub fn get_or_create_map(&self, key: &str) -> Result<LoroMap, JsValue> {
        if let Some(ValueOrContainer::Container(InnerContainer::Map(existing))) = self.0.get(key) {
            return Ok(LoroMap(existing));
        }
        self.0
            .insert_container(key, InnerMap::new())
            .map(LoroMap)
            .map_err(js_error)
    }

    #[wasm_bindgen(js_name = getOrCreateList)]
    pub fn get_or_create_list(&self, key: &str) -> Result<LoroList, JsValue> {
        if let Some(ValueOrContainer::Container(InnerContainer::List(existing))) = self.0.get(key) {
            return Ok(LoroList(existing));
        }
        self.0
            .insert_container(key, InnerList::new())
            .map(LoroList)
            .map_err(js_error)
    }

    pub fn keys(&self) -> Vec<String> {
        self.0.keys().map(|key| key.to_string()).collect()
    }

    #[wasm_bindgen(js_name = toJSON, unchecked_return_type = "Record<string, Value>")]
    pub fn to_json(&self) -> JsValue {
        to_js(&self.0.get_deep_value())
    }

    #[wasm_bindgen(unchecked_return_type = "Container | undefined")]
    pub fn parent(&self) -> JsValue {
        parent(&self.0)
    }
}

#[wasm_bindgen]
pub struct LoroList(InnerList);

#[wasm_bindgen]
impl LoroList {
    #[wasm_bindgen(getter, unchecked_return_type = "ContainerID")]
    pub fn id(&self) -> String {
        self.0.id().to_string()
    }

    #[wasm_bindgen(getter)]
    pub fn length(&self) -> usize {
        self.0.len()
    }

    #[wasm_bindgen(unchecked_return_type = "Value | Container | undefined")]
    pub fn get(&self, index: usize) -> JsValue {
        value_or_container_to_js(self.0.get(index))
    }

    #[wasm_bindgen(js_name = toArray, unchecked_return_type = "(Value | Container | undefined)[]")]
    pub fn to_array(&self) -> JsValue {
        (0..self.0.len())
            .map(|index| self.get(index))
            .collect::<Vec<_>>()
            .into()
    }

    pub fn delete(&self, index: usize, length: usize) -> Result<(), JsValue> {
        self.0.delete(index, length).map_err(js_error)
    }

    #[wasm_bindgen(js_name = insertMap)]
    pub fn insert_map(&self, index: usize) -> Result<LoroMap, JsValue> {
        self.0
            .insert_container(index, InnerMap::new())
            .map(LoroMap)
            .map_err(js_error)
    }

    #[wasm_bindgen(js_name = insertText)]
    pub fn insert_text(&self, index: usize) -> Result<LoroText, JsValue> {
        self.0
            .insert_container(index, InnerText::new())
            .map(LoroText)
            .map_err(js_error)
    }

    #[wasm_bindgen(unchecked_return_type = "Container | undefined")]
    pub fn parent(&self) -> JsValue {
        parent(&self.0)
    }

    #[wasm_bindgen(js_name = getCursor)]
    pub fn get_cursor(&self, index: usize) -> Option<Cursor> {
        self.0.get_cursor(index, Side::Middle).map(Cursor)
    }
}

#[wasm_bindgen]
pub struct LoroText(InnerText);

#[wasm_bindgen]
impl LoroText {
    #[wasm_bindgen(getter, unchecked_return_type = "ContainerID")]
    pub fn id(&self) -> String {
        self.0.id().to_string()
    }

    #[wasm_bindgen(getter)]
    pub fn length(&self) -> usize {
        self.0.len_utf16()
    }

    #[wasm_bindgen(js_name = toString)]
    pub fn text(&self) -> String {
        self.0.to_string()
    }

    pub fn insert(&self, index: usize, text: &str) -> Result<(), JsValue> {
        self.0.insert_utf16(index, text).map_err(js_error)
    }

    pub fn delete(&self, index: usize, length: usize) -> Result<(), JsValue> {
        self.0.delete_utf16(index, length).map_err(js_error)
    }

    #[wasm_bindgen(js_name = mark)]
    pub fn mark(
        &self,
        start: usize,
        end: usize,
        key: &str,
        #[wasm_bindgen(unchecked_param_type = "Value")] value: JsValue,
    ) -> Result<(), JsValue> {
        self.0
            .mark_utf16(start..end, key, from_js(&value)?)
            .map_err(js_error)
    }

    pub fn unmark(&self, start: usize, end: usize, key: &str) -> Result<(), JsValue> {
        self.0.unmark_utf16(start..end, key).map_err(js_error)
    }

    #[wasm_bindgen(js_name = toDelta, unchecked_return_type = "Delta<string>[]")]
    pub fn to_delta(&self) -> Result<JsValue, JsValue> {
        let json = serde_json::to_string(&self.0.to_delta()).map_err(js_error)?;
        Ok(parse_json(&json))
    }

    #[wasm_bindgen(js_name = applyDeltaJson)]
    pub fn apply_delta_json(&self, delta_json: &str) -> Result<(), JsValue> {
        let mut delta: Vec<TextDelta> = serde_json::from_str(delta_json).map_err(js_error)?;
        let mut utf16 = 0usize;
        let mut unicode = 0;
        for item in &mut delta {
            // Only retains and deletes advance through the original text.
            let length = match item {
                TextDelta::Retain { retain, .. } => retain,
                TextDelta::Delete { delete } => delete,
                TextDelta::Insert { .. } => continue,
            };
            utf16 = utf16
                .checked_add(*length)
                .ok_or_else(|| js_error("Invalid text delta length"))?;
            let next = self
                .0
                .convert_pos(utf16, PosType::Utf16, PosType::Unicode)
                .ok_or_else(|| js_error("Text delta must end at a Unicode character boundary"))?;
            *length = next - unicode;
            unicode = next;
        }
        self.0.apply_delta(&delta).map_err(js_error)
    }

    #[wasm_bindgen(unchecked_return_type = "Container | undefined")]
    pub fn parent(&self) -> JsValue {
        parent(&self.0)
    }

    #[wasm_bindgen(js_name = getCursor)]
    pub fn get_cursor(
        &self,
        index: usize,
        #[wasm_bindgen(unchecked_optional_param_type = "CursorSide")] side: Option<i32>,
    ) -> Option<Cursor> {
        let side = Side::from_i32(side.unwrap_or_default())?;
        let unicode = self
            .0
            .convert_pos(index, PosType::Utf16, PosType::Unicode)?;
        if self
            .0
            .convert_pos(unicode, PosType::Unicode, PosType::Utf16)?
            != index
        {
            return None;
        }
        text_boundary_cursor(&self.0, unicode, side)
    }
}

fn text_boundary_cursor(text: &InnerText, unicode: usize, side: Side) -> Option<Cursor> {
    // Loro returns the character at the index regardless of side. A left-affine
    // boundary references the previous character, including at the end of the text.
    let index = if side == Side::Left {
        match unicode.checked_sub(1) {
            Some(index) => index,
            None if text.is_attached() => {
                return Some(Cursor(InnerCursor::new(None, text.id(), side, 0)))
            }
            None => return None,
        }
    } else {
        unicode
    };
    let index = text.convert_pos(index, PosType::Unicode, PosType::Event)?;
    text.get_cursor(index, side).map(Cursor)
}

#[wasm_bindgen]
pub struct Cursor(pub(super) InnerCursor);

#[wasm_bindgen]
impl Cursor {
    pub fn decode(bytes: &[u8]) -> Result<Cursor, JsValue> {
        InnerCursor::decode(bytes).map(Cursor).map_err(js_error)
    }

    pub fn encode(&self) -> Vec<u8> {
        self.0.encode()
    }

    pub fn equals(&self, other: &Cursor) -> bool {
        self.0.id == other.0.id
            && self.0.container == other.0.container
            && self.0.side == other.0.side
    }

    #[wasm_bindgen(js_name = containerId, unchecked_return_type = "ContainerID")]
    pub fn container_id(&self) -> String {
        self.0.container.to_string()
    }
}

#[wasm_bindgen]
pub struct CursorPosition {
    pub offset: usize,
    side: Side,
    update: Option<Cursor>,
}

#[wasm_bindgen]
impl CursorPosition {
    #[wasm_bindgen(getter, unchecked_return_type = "CursorSide")]
    pub fn side(&self) -> i32 {
        self.side.to_i32()
    }

    #[wasm_bindgen(getter)]
    pub fn update(&self) -> Option<Cursor> {
        self.update.as_ref().map(|cursor| Cursor(cursor.0.clone()))
    }
}

#[wasm_bindgen]
pub struct VersionVector(InnerVersionVector);

#[wasm_bindgen]
impl VersionVector {
    pub fn decode(bytes: &[u8]) -> Result<VersionVector, JsValue> {
        InnerVersionVector::decode(bytes)
            .map(VersionVector)
            .map_err(js_error)
    }

    pub fn encode(&self) -> Vec<u8> {
        self.0.encode()
    }

    #[wasm_bindgen(js_name = includes)]
    pub fn includes(&self, other: &VersionVector) -> bool {
        self.0.includes_vv(&other.0)
    }
}

#[wasm_bindgen]
pub struct EphemeralStoreWasm(InnerEphemeralStore);

#[wasm_bindgen]
impl EphemeralStoreWasm {
    #[wasm_bindgen(constructor)]
    pub fn new(timeout: f64) -> Self {
        Self(InnerEphemeralStore::new(timeout as i64))
    }

    pub fn apply(&self, bytes: &[u8]) -> Result<(), JsValue> {
        self.0.apply(bytes).map_err(js_error)
    }

    pub fn encode(&self, key: &str) -> Vec<u8> {
        self.0.encode(key)
    }

    pub fn set(
        &self,
        key: &str,
        #[wasm_bindgen(unchecked_param_type = "Value")] value: JsValue,
    ) -> Result<(), JsValue> {
        self.0.set(key, from_js(&value)?);
        Ok(())
    }

    pub fn delete(&self, key: &str) {
        self.0.delete(key);
    }

    #[wasm_bindgen(unchecked_return_type = "Value | undefined")]
    pub fn get(&self, key: &str) -> JsValue {
        self.0
            .get(key)
            .map_or(JsValue::UNDEFINED, |value| to_js(&value))
    }

    #[wasm_bindgen(js_name = getAllStates, unchecked_return_type = "Record<string, Value>")]
    pub fn get_all_states(&self) -> JsValue {
        object(
            self.0
                .get_all_states()
                .into_iter()
                .map(|(key, value)| (key, to_js(&value))),
        )
    }

    #[wasm_bindgen(js_name = removeOutdated)]
    pub fn remove_outdated(&self) {
        self.0.remove_outdated();
    }

    #[wasm_bindgen(js_name = hasStates)]
    pub fn has_states(&self) -> bool {
        !self.0.keys().is_empty()
    }

    pub fn subscribe(
        &self,
        #[wasm_bindgen(unchecked_param_type = "(event: EphemeralEvent) => void")]
        listener: Function,
    ) -> Subscription {
        self.0
            .subscribe(Box::new(move |event| {
                let by = match event.by {
                    EphemeralEventTrigger::Local => "local",
                    EphemeralEventTrigger::Import => "import",
                    EphemeralEventTrigger::Timeout => "timeout",
                };
                let changed: Vec<_> = event
                    .added
                    .iter()
                    .chain(event.updated.iter())
                    .chain(event.removed.iter())
                    .cloned()
                    .collect();
                if let Err(err) = listener.call1(
                    &JsValue::UNDEFINED,
                    &object([
                        ("by".to_owned(), by.into()),
                        ("changed".to_owned(), changed.into()),
                    ]),
                ) {
                    console_error(&err);
                }
                true
            }))
            .into()
    }
}

#[wasm_bindgen]
pub struct UndoManager {
    inner: loro::InnerUndoManager,
    events: DocumentEvents,
}

#[wasm_bindgen]
impl UndoManager {
    #[wasm_bindgen(constructor)]
    pub fn new(doc: &LoroDoc, merge_interval_ms: f64) -> Self {
        let manager = loro::InnerUndoManager::new(doc.inner.inner());
        manager.set_max_undo_steps(100);
        manager.set_merge_interval(merge_interval_ms as i64);
        Self {
            inner: manager,
            events: doc.events.clone(),
        }
    }

    #[wasm_bindgen(js_name = addExcludeOriginPrefix)]
    pub fn add_exclude_origin_prefix(&self, prefix: &str) {
        self.inner.add_exclude_origin_prefix(prefix);
    }

    #[wasm_bindgen(js_name = recordNewCheckpoint)]
    pub fn record_new_checkpoint(&self) -> Result<(), JsValue> {
        let result = self.inner.record_new_checkpoint();
        self.events.deliver();
        result.map_err(js_error)
    }

    #[wasm_bindgen(js_name = setMergeInterval)]
    pub fn set_merge_interval(&self, interval_ms: u32) {
        self.inner.set_merge_interval(i64::from(interval_ms));
    }

    #[wasm_bindgen(js_name = startGroup)]
    pub fn start_group(&self) -> Result<(), JsValue> {
        self.inner.group_start().map_err(js_error)
    }

    #[wasm_bindgen(js_name = endGroup)]
    pub fn end_group(&self) {
        self.inner.group_end();
    }

    #[wasm_bindgen(js_name = undoCount)]
    pub fn undo_count(&self) -> usize {
        self.inner.undo_count()
    }

    #[wasm_bindgen(js_name = canUndo)]
    pub fn can_undo(&self) -> bool {
        self.inner.can_undo()
    }

    #[wasm_bindgen(js_name = canRedo)]
    pub fn can_redo(&self) -> bool {
        self.inner.can_redo()
    }

    pub fn undo(&self) -> Result<bool, JsValue> {
        let result = self.inner.undo();
        self.events.deliver();
        result.map_err(js_error)
    }

    pub fn redo(&self) -> Result<bool, JsValue> {
        let result = self.inner.redo();
        self.events.deliver();
        result.map_err(js_error)
    }

    #[wasm_bindgen(js_name = setOnPush)]
    pub fn set_on_push(
        &self,
        #[wasm_bindgen(unchecked_optional_param_type = "(isUndo: boolean) => Uint8Array[]")]
        listener: Option<Function>,
    ) {
        use loro::{UndoItemMeta, UndoOrRedo};
        self.inner
            .set_on_push(listener.map(|listener| -> loro::undo::OnPush {
                Box::new(move |kind, _, _| {
                    let mut meta = UndoItemMeta::new();
                    match listener.call1(
                        &JsValue::UNDEFINED,
                        &matches!(kind, UndoOrRedo::Undo).into(),
                    ) {
                        Ok(cursors) => {
                            if let Ok(LoroValue::List(cursors)) = from_js(&cursors) {
                                for cursor in cursors.iter() {
                                    if let LoroValue::Binary(bytes) = cursor {
                                        if let Ok(cursor) = InnerCursor::decode(bytes) {
                                            meta.add_cursor(&cursor);
                                        }
                                    }
                                }
                            }
                        }
                        Err(err) => console_error(&err),
                    }
                    meta
                })
            }));
    }

    #[wasm_bindgen(js_name = setOnPop)]
    pub fn set_on_pop(
        &self,
        #[wasm_bindgen(unchecked_optional_param_type = "(cursors: Cursor[]) => void")]
        listener: Option<Function>,
    ) {
        self.inner
            .set_on_pop(listener.map(|listener| -> loro::OnPop {
                Box::new(move |_, _, meta| {
                    let cursors: Vec<JsValue> = meta
                        .cursors
                        .into_iter()
                        .map(|cursor| Cursor(cursor.cursor).into())
                        .collect();
                    if let Err(err) = listener.call1(&JsValue::UNDEFINED, &cursors.into()) {
                        console_error(&err);
                    }
                })
            }));
    }
}
