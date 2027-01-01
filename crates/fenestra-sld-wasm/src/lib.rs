use fenestra_core::{parse_sld, sld_to_symbology};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(js_name = "sldToSymbology")]
pub fn wasm_sld_to_symbology(xml: &str) -> Result<String, JsError> {
    let conversion = sld_to_symbology(&parse_sld(xml)?, None, None)?;
    Ok(serde_json::to_string(&conversion)?)
}
