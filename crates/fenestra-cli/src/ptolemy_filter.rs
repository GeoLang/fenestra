use crate::source::SourceError;
use fenestra_core::BboxFilter;
use serde_json::{Value, json};

pub fn ptolemy_filter(filter: &Value) -> Result<Value, SourceError> {
    let op = filter.get("op").and_then(Value::as_str);
    let args = filter.get("args").and_then(Value::as_array);
    let (Some(op), Some(args)) = (op, args) else {
        return Err(refused("every CQL2 expression needs an op and args"));
    };
    match (op, args.as_slice()) {
        ("and" | "or", [_, _, ..]) => {
            let operands = args
                .iter()
                .map(ptolemy_filter)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!({"op": op, "args": operands}))
        }
        ("not", [operand]) => Ok(json!({"op": "not", "args": [ptolemy_filter(operand)?]})),
        ("=" | "<" | ">" | "<=" | ">=", [property, value]) => {
            Ok(json!({"op": op, "args": [attribute(property)?, scalar(value)?]}))
        }
        // ptolemy has != for the <> of CQL2
        ("<>", [property, value]) => {
            Ok(json!({"op": "!=", "args": [attribute(property)?, scalar(value)?]}))
        }
        ("like", [property, pattern]) => {
            Ok(json!({"op": "like", "args": [attribute(property)?, like_pattern(pattern)?]}))
        }
        ("between", [property, low, high]) if low.is_number() && high.is_number() => {
            Ok(json!({"op": "between", "args": [attribute(property)?, low, high]}))
        }
        ("in", [property, Value::Array(values)]) if !values.is_empty() => {
            let property = attribute(property)?;
            // ptolemy compares the values of in as text, so 5 does not match 5.0
            let equals = values
                .iter()
                .map(|value| Ok(json!({"op": "=", "args": [property, scalar(value)?]})))
                .collect::<Result<Vec<_>, SourceError>>()?;
            Ok(json!({"op": "or", "args": equals}))
        }
        ("isNull", [property]) => Ok(json!({"op": "isNull", "args": [attribute(property)?]})),
        ("s_intersects" | "s_within" | "s_contains", [property, geometry]) => {
            if property_name(property)? != GEOMETRY_PROPERTY {
                return Err(refused(format!(
                    "{op} compares the {GEOMETRY_PROPERTY} property only"
                )));
            }
            Ok(json!({"op": op, "args": [property, geometry_literal(geometry)?]}))
        }
        _ => Err(refused(format!(
            "{op} with {} args is not supported",
            args.len()
        ))),
    }
}

pub fn intersects(bbox: &BboxFilter) -> Value {
    let polygon = json!({"type": "Polygon", "coordinates": rectangle(
        [bbox.min_x, bbox.min_y, bbox.max_x, bbox.max_y],
    )});
    json!({"op": "s_intersects", "args": [{"property": GEOMETRY_PROPERTY}, polygon]})
}

const GEOMETRY_PROPERTY: &str = "geometry";

fn refused(reason: impl std::fmt::Display) -> SourceError {
    SourceError::InvalidQuery(format!("filter: {reason}"))
}

fn property_name(operand: &Value) -> Result<&str, SourceError> {
    let name = operand
        .get("property")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            refused(format!(
                "the first operand must be a property, got {operand}"
            ))
        })?;
    refuse_nul(name)?;
    Ok(name)
}

fn attribute(operand: &Value) -> Result<&Value, SourceError> {
    // ptolemy reads geometry outside a spatial op as an attribute no feature has
    if property_name(operand)? == GEOMETRY_PROPERTY {
        return Err(refused(format!(
            "{GEOMETRY_PROPERTY} can be used in s_intersects, s_within and s_contains only"
        )));
    }
    Ok(operand)
}

fn refuse_nul(text: &str) -> Result<(), SourceError> {
    // postgres raises on a nul character in text
    if text.contains('\0') {
        return Err(refused("text must not have a nul character"));
    }
    Ok(())
}

fn scalar(operand: &Value) -> Result<&Value, SourceError> {
    match operand {
        Value::String(text) => refuse_nul(text)?,
        Value::Number(_) | Value::Bool(_) => {}
        _ => {
            return Err(refused(format!(
                "a value must be a text, number or boolean, got {operand}"
            )));
        }
    }
    Ok(operand)
}

fn like_pattern(operand: &Value) -> Result<&Value, SourceError> {
    let Some(pattern) = operand.as_str() else {
        return Err(refused(format!(
            "a like pattern must be a text, got {operand}"
        )));
    };
    refuse_nul(pattern)?;
    let trailing_backslashes = pattern.len() - pattern.trim_end_matches('\\').len();
    // postgres raises on a pattern that ends with its escape character
    if trailing_backslashes % 2 == 1 {
        return Err(refused(
            "a like pattern must not end with a single backslash",
        ));
    }
    Ok(operand)
}

fn geometry_literal(operand: &Value) -> Result<Value, SourceError> {
    if let Some(bbox) = operand.get("bbox") {
        return bbox_geometry(bbox);
    }
    check_positions(operand)?;
    Ok(operand.clone())
}

fn check_positions(geometry: &Value) -> Result<(), SourceError> {
    match geometry {
        Value::Array(position) if position.first().is_some_and(Value::is_number) => {
            let ordinate = |index: usize| position.get(index).and_then(Value::as_f64);
            let is_on_earth = ordinate(0).is_some_and(|longitude| longitude.abs() <= 180.0)
                && ordinate(1).is_some_and(|latitude| latitude.abs() <= 90.0);
            if !is_on_earth {
                return Err(refused(format!(
                    "{geometry} is not a longitude and latitude"
                )));
            }
            Ok(())
        }
        Value::Array(items) => items.iter().try_for_each(check_positions),
        Value::Object(members) => ["coordinates", "geometries"]
            .iter()
            .filter_map(|name| members.get(*name))
            .try_for_each(check_positions),
        _ => Err(refused("a geometry must be GeoJSON or a bbox")),
    }
}

fn rectangle([west, south, east, north]: [f64; 4]) -> Value {
    json!([[
        [west, south],
        [east, south],
        [east, north],
        [west, north],
        [west, south]
    ]])
}

fn bbox_geometry(bbox: &Value) -> Result<Value, SourceError> {
    let numbers: Vec<f64> = bbox
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_f64)
        .collect();
    let [west, south, east, north] = numbers[..] else {
        return Err(refused(format!("a bbox must be four numbers, got {bbox}")));
    };
    if south > north {
        return Err(refused("a bbox must have its south side first"));
    }
    let geometry = if west > east {
        json!({"type": "MultiPolygon", "coordinates": [
            rectangle([west, south, 180.0, north]),
            rectangle([-180.0, south, east, north]),
        ]})
    } else {
        json!({"type": "Polygon", "coordinates": rectangle([west, south, east, north])})
    };
    check_positions(&geometry)?;
    Ok(geometry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn property(name: &str) -> Value {
        json!({"property": name})
    }

    #[test]
    fn a_filter_is_written_the_way_ptolemy_reads_it() {
        let rent = property("rent");
        for (filter, expected) in [
            (
                json!({"op": "<>", "args": [rent, 5]}),
                json!({"op": "!=", "args": [rent, 5]}),
            ),
            (
                json!({"op": "in", "args": [rent, [5, 6.5]]}),
                json!({"op": "or", "args": [
                    {"op": "=", "args": [rent, 5]},
                    {"op": "=", "args": [rent, 6.5]},
                ]}),
            ),
            (
                json!({"op": "not", "args": [{"op": "isNull", "args": [rent]}]}),
                json!({"op": "not", "args": [{"op": "isNull", "args": [rent]}]}),
            ),
            (
                json!({"op": "s_within", "args": [property("geometry"), {"bbox": [1, 2, 3, 4]}]}),
                json!({"op": "s_within", "args": [property("geometry"), {
                    "type": "Polygon",
                    "coordinates": [[[1.0, 2.0], [3.0, 2.0], [3.0, 4.0], [1.0, 4.0], [1.0, 2.0]]],
                }]}),
            ),
            (
                json!({"op": "s_intersects", "args": [
                    property("geometry"), {"bbox": [170, -1, -170, 1]},
                ]}),
                json!({"op": "s_intersects", "args": [property("geometry"), {
                    "type": "MultiPolygon",
                    "coordinates": [
                        [[[170.0, -1.0], [180.0, -1.0], [180.0, 1.0], [170.0, 1.0], [170.0, -1.0]]],
                        [[[-180.0, -1.0], [-170.0, -1.0], [-170.0, 1.0], [-180.0, 1.0],
                          [-180.0, -1.0]]],
                    ],
                }]}),
            ),
        ] {
            assert_eq!(ptolemy_filter(&filter).unwrap(), expected, "{filter}");
        }
    }

    #[test]
    fn what_ptolemy_misreads_is_refused() {
        let rent = property("rent");
        let geometry = property("geometry");
        for filter in [
            json!(true),
            json!({"rent": 5}),
            json!({"op": "=", "args": [rent, 5, 6]}),
            json!({"op": "=", "args": ["rent", 5]}),
            json!({"op": "=", "args": [rent, property("price")]}),
            json!({"op": "=", "args": [rent, {"date": "2020-01-01"}]}),
            json!({"op": "=", "args": [rent, null]}),
            json!({"op": "=", "args": [rent, "a\0b"]}),
            json!({"op": "eq", "args": [rent, 5]}),
            json!({"op": "and", "args": [{"op": "=", "args": [rent, 5]}]}),
            json!({"op": "not", "args": [
                {"op": "=", "args": [rent, 5]}, {"op": "=", "args": [rent, 6]},
            ]}),
            json!({"op": "in", "args": [rent, 5, 6]}),
            json!({"op": "in", "args": [rent, []]}),
            json!({"op": "between", "args": [rent, "a", "b"]}),
            json!({"op": "like", "args": [rent, "a\\"]}),
            json!({"op": "like", "args": [{"op": "casei", "args": [rent]}, "a%"]}),
            json!({"op": "isNull", "args": [geometry]}),
            json!({"op": "=", "args": [geometry, "x"]}),
            json!({"op": "s_touches", "args": [geometry, {"bbox": [1, 2, 3, 4]}]}),
            json!({"op": "s_intersects", "args": [rent, {"bbox": [1, 2, 3, 4]}]}),
            json!({"op": "s_intersects", "args": [geometry, {"bbox": [1, 2, 0, 3, 4, 9]}]}),
            json!({"op": "s_intersects", "args": [geometry, {"bbox": [1, 4, 3, 2]}]}),
            json!({"op": "s_intersects", "args": [
                geometry, {"bbox": [1_000_000, 1_000_000, 2_000_000, 2_000_000]},
            ]}),
            json!({"op": "s_intersects", "args": [
                geometry, {"type": "Point", "coordinates": [7.4, 91]},
            ]}),
            json!({"op": "or", "args": [
                {"op": "=", "args": [rent, 5]}, {"op": "t_after", "args": [rent, "x"]},
            ]}),
        ] {
            assert!(
                matches!(ptolemy_filter(&filter), Err(SourceError::InvalidQuery(_))),
                "{filter}"
            );
        }
    }
}
