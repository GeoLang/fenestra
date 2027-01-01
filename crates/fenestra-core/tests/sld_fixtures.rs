use fenestra_core::{Error, SymbologyConversion, parse_sld, sld_to_symbology};
use serde_json::{Map, Value, json};
use std::path::Path;

fn convert(xml: &str) -> Result<SymbologyConversion, Error> {
    sld_to_symbology(&parse_sld(xml)?, None, None)
}

#[test]
fn every_sld_fixture_has_its_recorded_answer() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sld");
    let recorded = std::fs::read_to_string(directory.join("answers.json")).unwrap();
    let mut answers = Map::new();
    for entry in directory.read_dir().unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|extension| extension == "sld") {
            let answer = match convert(&std::fs::read_to_string(&path).unwrap()) {
                Ok(conversion) => serde_json::to_value(conversion).unwrap(),
                Err(error) => json!({ "error": error.to_string() }),
            };
            answers.insert(
                path.file_name().unwrap().to_string_lossy().into_owned(),
                answer,
            );
        }
    }
    let answers = Value::Object(answers);
    assert_eq!(
        answers,
        serde_json::from_str::<Value>(&recorded).unwrap(),
        "answers.json must be\n{answers:#}"
    );
}
