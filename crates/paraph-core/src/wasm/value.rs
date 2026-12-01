use loro::LoroValue;
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    type Uint8Array;

    #[wasm_bindgen(method, getter)]
    fn length(this: &Uint8Array) -> usize;

    #[wasm_bindgen(method, indexing_getter)]
    fn at(this: &Uint8Array, index: usize) -> u8;

    #[wasm_bindgen(js_namespace = Object, js_name = keys, catch)]
    fn object_keys(value: &JsValue) -> Result<Vec<JsValue>, JsValue>;

    #[wasm_bindgen(js_namespace = Object, js_name = fromEntries)]
    fn from_entries(entries: Vec<JsValue>) -> JsValue;

    #[wasm_bindgen(js_namespace = Reflect, js_name = get, catch)]
    fn get(value: &JsValue, key: &JsValue) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(js_namespace = JSON, js_name = parse)]
    pub(super) fn parse_json(json: &str) -> JsValue;
}

pub(super) fn js_error(error: impl std::fmt::Display) -> JsValue {
    JsError::new(&error.to_string()).into()
}

pub(super) fn object(entries: impl IntoIterator<Item = (String, JsValue)>) -> JsValue {
    from_entries(
        entries
            .into_iter()
            .map(|(key, value)| vec![key.into(), value].into())
            .collect(),
    )
}

pub(super) fn to_js(value: &LoroValue) -> JsValue {
    match value {
        LoroValue::Null => JsValue::NULL,
        LoroValue::Bool(value) => (*value).into(),
        LoroValue::Double(value) => (*value).into(),
        LoroValue::I64(value) => (*value as f64).into(),
        LoroValue::String(value) => JsValue::from_str(value),
        LoroValue::Binary(value) => value.as_slice().to_vec().into(),
        LoroValue::List(values) => values.iter().map(to_js).collect::<Vec<_>>().into(),
        LoroValue::Map(values) => object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), to_js(value))),
        ),
        LoroValue::Container(id) => id.to_string().into(),
    }
}

pub(super) fn from_js(value: &JsValue) -> Result<LoroValue, JsValue> {
    if value.is_null_or_undefined() {
        return Ok(LoroValue::Null);
    }
    if let Some(value) = value.as_bool() {
        return Ok(value.into());
    }
    if let Some(value) = value.as_f64() {
        return Ok(
            if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 {
                (value as i64).into()
            } else {
                value.into()
            },
        );
    }
    if let Some(value) = value.as_string() {
        return Ok(value.into());
    }
    from_object(value, 0)
}

fn from_object(value: &JsValue, depth: usize) -> Result<LoroValue, JsValue> {
    if depth >= 128 || !value.is_object() {
        return Err(js_error("Invalid Loro value"));
    }
    if value.is_instance_of::<Uint8Array>() {
        let bytes = value.clone().unchecked_into::<Uint8Array>();
        return Ok((0..bytes.length())
            .map(|index| bytes.at(index))
            .collect::<Vec<_>>()
            .into());
    }
    if value.is_array() {
        let len = get(value, &"length".into())?.as_f64().unwrap_or_default() as usize;
        let mut values = Vec::with_capacity(len);
        for index in 0..len {
            values.push(from_js_at(&get(value, &JsValue::from(index))?, depth + 1)?);
        }
        return Ok(values.into());
    }
    let mut entries = std::collections::HashMap::new();
    for key in object_keys(value)? {
        let nested = from_js_at(&get(value, &key)?, depth + 1)?;
        entries.insert(key.as_string().unwrap_or_default(), nested);
    }
    Ok(entries.into())
}

fn from_js_at(value: &JsValue, depth: usize) -> Result<LoroValue, JsValue> {
    if value.is_object() {
        from_object(value, depth)
    } else {
        from_js(value)
    }
}
