//! Styled Layer Descriptor (SLD) / Symbology Encoding (SE) parser.
//!
//! Parses SLD/SE XML for point, line, polygon, and text symbolizers
//! with fill, stroke, and mark styling. A rule keeps every symbolizer
//! in document order.

use crate::Error;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

/// A parsed SLD style document.
#[derive(Debug, Clone)]
pub struct StyledLayerDescriptor {
    pub named_layers: Vec<NamedLayer>,
}

/// A named layer within an SLD.
#[derive(Debug, Clone)]
pub struct NamedLayer {
    pub name: String,
    pub styles: Vec<Style>,
}

#[derive(Debug, Clone, Default)]
pub struct Style {
    pub name: Option<String>,
    pub feature_type_styles: Vec<Vec<Rule>>,
}

impl Style {
    pub fn rules(&self) -> impl Iterator<Item = &Rule> {
        self.feature_type_styles.iter().flatten()
    }
}

/// A rendering rule with optional filter and symbolizers.
#[derive(Debug, Clone)]
pub struct Rule {
    pub name: Option<String>,
    pub filter: Option<Filter>,
    pub min_scale: Option<f64>,
    pub max_scale: Option<f64>,
    pub symbolizers: Vec<Symbolizer>,
}

/// The test that selects the features a rule applies to.
#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    Comparison {
        property: String,
        op: ComparisonOp,
        value: String,
    },
    Between {
        property: String,
        lower: String,
        upper: String,
    },
    /// `<ElseFilter/>`: the features no other rule in the FeatureTypeStyle matched.
    Else,
    /// A filter element this parser does not model, by its local element name.
    Unsupported(String),
}

/// A binary comparison between a property and a literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComparisonOp {
    EqualTo,
    NotEqualTo,
    LessThan,
    LessThanOrEqualTo,
    GreaterThan,
    GreaterThanOrEqualTo,
}

/// A symbolizer defining how to render a feature.
#[derive(Debug, Clone)]
pub enum Symbolizer {
    Point(PointSymbolizer),
    Line(LineSymbolizer),
    Polygon(PolygonSymbolizer),
    Text(TextSymbolizer),
}

/// Point symbolizer with optional mark or external graphic.
#[derive(Debug, Clone)]
pub struct PointSymbolizer {
    pub graphic: Graphic,
}

/// Line symbolizer with stroke properties.
#[derive(Debug, Clone)]
pub struct LineSymbolizer {
    pub stroke: Stroke,
}

/// Polygon symbolizer with fill and stroke.
#[derive(Debug, Clone)]
pub struct PolygonSymbolizer {
    pub fill: Option<Fill>,
    pub stroke: Option<Stroke>,
}

/// Text symbolizer for labels.
#[derive(Debug, Clone)]
pub struct TextSymbolizer {
    pub label_property: String,
    pub font_family: Option<String>,
    pub font_size: Option<f64>,
    pub fill: Option<Fill>,
}

/// A graphic element (mark or external).
#[derive(Debug, Clone)]
pub struct Graphic {
    pub mark: Option<Mark>,
    pub size: Option<f64>,
    pub rotation: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WellKnownName {
    #[default]
    Square,
    Circle,
    Triangle,
    Star,
    Cross,
    X,
}

/// A well-known mark shape.
#[derive(Debug, Clone)]
pub struct Mark {
    pub well_known_name: WellKnownName,
    pub fill: Option<Fill>,
    pub stroke: Option<Stroke>,
}

/// Fill styling.
#[derive(Debug, Clone)]
pub struct Fill {
    pub color: Option<String>,
    pub opacity: Option<f64>,
}

/// Stroke styling.
#[derive(Debug, Clone)]
pub struct Stroke {
    pub color: Option<String>,
    pub width: Option<f64>,
    pub opacity: Option<f64>,
    pub dash_array: Option<Vec<f64>>,
    pub dash_offset: Option<f64>,
}

#[derive(Default)]
struct Element {
    name: String,
    parameter_name: Option<String>,
    children: Vec<Element>,
    text: String,
}

impl Element {
    fn open(start: &BytesStart<'_>) -> Result<Element, Error> {
        let parameter_name = match start.try_get_attribute("name").map_err(unreadable_sld)? {
            Some(attribute) => Some(
                attribute
                    .normalized_value(XmlVersion::Implicit1_0)
                    .map_err(unreadable_sld)?
                    .into_owned(),
            ),
            None => None,
        };
        Ok(Element {
            name: start.local_name().as_ref().to_string(),
            parameter_name,
            children: Vec::new(),
            text: String::new(),
        })
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> {
        self.children.iter().filter(move |child| child.name == name)
    }

    fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|child| child.name == name)
    }

    fn child_text(&self, name: &str) -> Option<String> {
        self.child(name).map(|child| child.text.trim().to_string())
    }

    fn parameter(&self, name: &str) -> Option<&Element> {
        self.children
            .iter()
            .find(|child| child.parameter_name.as_deref() == Some(name))
    }

    fn literal(&self) -> Option<&str> {
        let text = self.child("Literal").unwrap_or(self).text.trim();
        (!text.is_empty()).then_some(text)
    }
}

fn unreadable_sld(reason: impl std::fmt::Display) -> Error {
    Error::InvalidRequest(format!("the SLD is not readable XML: {reason}"))
}

const MAX_ELEMENT_DEPTH: usize = 256;

fn parse_xml(xml: &str) -> Result<Element, Error> {
    let mut reader = Reader::from_str(xml);
    let mut open = vec![Element::default()];
    loop {
        let event = reader.read_event().map_err(unreadable_sld)?;
        let current = open.last_mut().expect("the document holder stays open");
        match event {
            Event::Start(start) => {
                // rust drops an element tree one stack frame per level, so deeper documents overflow the stack
                if open.len() > MAX_ELEMENT_DEPTH {
                    return Err(unreadable_sld(format!(
                        "elements nest more than {MAX_ELEMENT_DEPTH} levels deep"
                    )));
                }
                open.push(Element::open(&start)?);
            }
            Event::Empty(start) => current.children.push(Element::open(&start)?),
            Event::End(_) => {
                let closed = open
                    .pop()
                    .expect("quick-xml matches every end tag with its start tag");
                open.last_mut()
                    .expect("quick-xml matches every end tag with its start tag")
                    .children
                    .push(closed);
            }
            Event::Text(text) => current.text.push_str(&text.xml10_content()),
            Event::CData(data) => current.text.push_str(&data.xml10_content()),
            Event::GeneralRef(reference) => {
                match reference.resolve_char_ref().map_err(unreadable_sld)? {
                    Some(character) => current.text.push(character),
                    None => {
                        current
                            .text
                            .push_str(resolve_predefined_entity(&reference).ok_or_else(|| {
                                unreadable_sld(format!("unknown entity &{};", &*reference))
                            })?)
                    }
                }
            }
            Event::Eof => break,
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) => {}
        }
    }
    // quick-xml reaches the end of a truncated document without an error
    if open.len() > 1 {
        return Err(unreadable_sld("the document ends inside an element"));
    }
    Ok(open.pop().expect("the document holder stays open"))
}

/// Parse an SLD XML document.
pub fn parse_sld(xml: &str) -> Result<StyledLayerDescriptor, Error> {
    let document = parse_xml(xml)?;
    let named_layers = document
        .children
        .iter()
        .flat_map(|root| root.children_named("NamedLayer"))
        .map(parse_named_layer)
        .collect::<Result<_, _>>()?;
    Ok(StyledLayerDescriptor { named_layers })
}

fn parse_named_layer(layer: &Element) -> Result<NamedLayer, Error> {
    Ok(NamedLayer {
        name: layer.child_text("Name").unwrap_or_default(),
        styles: layer
            .children_named("UserStyle")
            .map(parse_user_style)
            .collect::<Result<_, _>>()?,
    })
}

fn parse_user_style(style: &Element) -> Result<Style, Error> {
    let mut feature_type_styles = Vec::new();
    for rule_parent in std::iter::once(style).chain(style.children_named("FeatureTypeStyle")) {
        let rules: Vec<Rule> = rule_parent
            .children_named("Rule")
            .map(parse_rule)
            .collect::<Result<_, _>>()?;
        if !rules.is_empty() {
            feature_type_styles.push(rules);
        }
    }
    Ok(Style {
        name: style.child_text("Name"),
        feature_type_styles,
    })
}

fn parse_rule(rule: &Element) -> Result<Rule, Error> {
    let mut symbolizers = Vec::new();
    for child in &rule.children {
        symbolizers.push(match child.name.as_str() {
            "PointSymbolizer" => Symbolizer::Point(parse_point_symbolizer(child)?),
            "LineSymbolizer" => Symbolizer::Line(parse_line_symbolizer(child)?),
            "PolygonSymbolizer" => Symbolizer::Polygon(PolygonSymbolizer {
                fill: parse_fill(child)?,
                stroke: parse_stroke(child)?,
            }),
            "TextSymbolizer" => Symbolizer::Text(parse_text_symbolizer(child)?),
            _ => continue,
        });
    }
    Ok(Rule {
        name: rule.child_text("Name"),
        filter: parse_filter(rule),
        min_scale: child_number(rule, "MinScaleDenominator")?,
        max_scale: child_number(rule, "MaxScaleDenominator")?,
        symbolizers,
    })
}

const COMPARISON_TAGS: [(&str, ComparisonOp); 6] = [
    ("PropertyIsEqualTo", ComparisonOp::EqualTo),
    ("PropertyIsNotEqualTo", ComparisonOp::NotEqualTo),
    ("PropertyIsLessThan", ComparisonOp::LessThan),
    (
        "PropertyIsLessThanOrEqualTo",
        ComparisonOp::LessThanOrEqualTo,
    ),
    ("PropertyIsGreaterThan", ComparisonOp::GreaterThan),
    (
        "PropertyIsGreaterThanOrEqualTo",
        ComparisonOp::GreaterThanOrEqualTo,
    ),
];

fn parse_filter(rule: &Element) -> Option<Filter> {
    if rule.child("ElseFilter").is_some() {
        return Some(Filter::Else);
    }
    let test = rule.child("Filter")?.children.first()?;
    parse_comparison(test)
        .or_else(|| parse_between(test))
        .or_else(|| Some(Filter::Unsupported(test.name.clone())))
}

fn parse_comparison(test: &Element) -> Option<Filter> {
    let (_, op) = COMPARISON_TAGS.iter().find(|(tag, _)| *tag == test.name)?;
    Some(Filter::Comparison {
        property: test.child_text("PropertyName")?,
        op: *op,
        value: test.child_text("Literal")?,
    })
}

fn parse_between(test: &Element) -> Option<Filter> {
    if test.name != "PropertyIsBetween" {
        return None;
    }
    Some(Filter::Between {
        property: test.child_text("PropertyName")?,
        lower: test.child("LowerBoundary")?.literal()?.to_string(),
        upper: test.child("UpperBoundary")?.literal()?.to_string(),
    })
}

fn parse_point_symbolizer(symbolizer: &Element) -> Result<PointSymbolizer, Error> {
    let graphic = match symbolizer.child("Graphic") {
        Some(graphic) => Graphic {
            mark: graphic.child("Mark").map(parse_mark).transpose()?,
            size: within_size_limit("Size", child_number(graphic, "Size")?)?,
            rotation: child_number(graphic, "Rotation")?,
        },
        None => Graphic {
            mark: None,
            size: None,
            rotation: None,
        },
    };
    Ok(PointSymbolizer { graphic })
}

const WELL_KNOWN_NAMES: [(&str, WellKnownName); 6] = [
    ("square", WellKnownName::Square),
    ("circle", WellKnownName::Circle),
    ("triangle", WellKnownName::Triangle),
    ("star", WellKnownName::Star),
    ("cross", WellKnownName::Cross),
    ("x", WellKnownName::X),
];

fn parse_well_known_name(element: &Element) -> Result<WellKnownName, Error> {
    let text = literal_text(element, "WellKnownName")?;
    WELL_KNOWN_NAMES
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(&text))
        .map(|(_, well_known_name)| *well_known_name)
        .ok_or_else(|| {
            let known = WELL_KNOWN_NAMES.map(|(name, _)| name).join(", ");
            Error::InvalidRequest(format!(
                "WellKnownName in the SLD must be one of {known}, got {text}"
            ))
        })
}

fn parse_mark(mark: &Element) -> Result<Mark, Error> {
    Ok(Mark {
        well_known_name: mark
            .child("WellKnownName")
            .map(parse_well_known_name)
            .transpose()?
            .unwrap_or_default(),
        fill: parse_fill(mark)?,
        stroke: parse_stroke(mark)?,
    })
}

fn parse_line_symbolizer(symbolizer: &Element) -> Result<LineSymbolizer, Error> {
    let stroke = parse_stroke(symbolizer)?.unwrap_or(Stroke {
        color: Some("#000000".into()),
        width: Some(1.0),
        opacity: None,
        dash_array: None,
        dash_offset: None,
    });
    Ok(LineSymbolizer { stroke })
}

fn parse_text_symbolizer(symbolizer: &Element) -> Result<TextSymbolizer, Error> {
    let label_property = symbolizer
        .child("Label")
        .and_then(|label| label.child_text("PropertyName"))
        .unwrap_or_else(|| "name".into());
    let (font_family, font_size) = match symbolizer.child("Font") {
        Some(font) => (
            parameter_text(font, "font-family")?,
            within_size_limit("font-size", parameter_number(font, "font-size")?)?,
        ),
        None => (None, None),
    };
    Ok(TextSymbolizer {
        label_property,
        font_family,
        font_size,
        fill: parse_fill(symbolizer)?,
    })
}

fn parse_fill(symbolizer: &Element) -> Result<Option<Fill>, Error> {
    let Some(fill) = symbolizer.child("Fill") else {
        return Ok(None);
    };
    Ok(Some(Fill {
        color: parameter_color(fill, "fill")?,
        opacity: parameter_number(fill, "fill-opacity")?,
    }))
}

fn parse_stroke(symbolizer: &Element) -> Result<Option<Stroke>, Error> {
    let Some(stroke) = symbolizer.child("Stroke") else {
        return Ok(None);
    };
    let dash_array = parameter_text(stroke, "stroke-dasharray")?
        .map(|dashes| {
            dashes
                .split(|character: char| character == ',' || character.is_whitespace())
                .filter(|dash| !dash.is_empty())
                .map(parse_dash_length)
                .collect::<Result<Vec<f64>, Error>>()
        })
        .transpose()?;
    Ok(Some(Stroke {
        color: parameter_color(stroke, "stroke")?,
        width: within_size_limit("stroke-width", parameter_number(stroke, "stroke-width")?)?,
        opacity: parameter_number(stroke, "stroke-opacity")?,
        dash_array,
        dash_offset: parameter_number(stroke, "stroke-dashoffset")?,
    }))
}

fn parse_dash_length(text: &str) -> Result<f64, Error> {
    let length = parse_number("stroke-dasharray", text)?;
    if length < 0.0 {
        return Err(Error::InvalidRequest(format!(
            "stroke-dasharray in the SLD must not be negative, got {text}"
        )));
    }
    Ok(length)
}

fn literal_text(element: &Element, name: &str) -> Result<String, Error> {
    element
        .literal()
        .map(str::to_string)
        .ok_or_else(|| Error::InvalidRequest(format!("{name} in the SLD must be a literal value")))
}

fn parse_number(name: &str, text: &str) -> Result<f64, Error> {
    text.parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
        .ok_or_else(|| {
            Error::InvalidRequest(format!("{name} in the SLD must be a number, got {text}"))
        })
}

const MAX_SIZE_PIXELS: f64 = 500.0;

fn within_size_limit(name: &str, size: Option<f64>) -> Result<Option<f64>, Error> {
    if let Some(size) = size
        && size > MAX_SIZE_PIXELS
    {
        return Err(Error::InvalidRequest(format!(
            "{name} in the SLD must be at most {MAX_SIZE_PIXELS} pixels, got {size}"
        )));
    }
    Ok(size)
}

fn child_number(parent: &Element, name: &str) -> Result<Option<f64>, Error> {
    parent
        .child(name)
        .map(|child| parse_number(name, &literal_text(child, name)?))
        .transpose()
}

fn parameter_text(parent: &Element, name: &str) -> Result<Option<String>, Error> {
    parent
        .parameter(name)
        .map(|parameter| literal_text(parameter, name))
        .transpose()
}

fn parameter_color(parent: &Element, name: &str) -> Result<Option<String>, Error> {
    let color = parameter_text(parent, name)?;
    if let Some(color) = &color
        && !color.is_ascii()
    {
        return Err(Error::InvalidRequest(format!(
            "{name} in the SLD must be a color written as #RRGGBB, got {color}"
        )));
    }
    Ok(color)
}

fn parameter_number(parent: &Element, name: &str) -> Result<Option<f64>, Error> {
    parameter_text(parent, name)?
        .map(|text| parse_number(name, &text))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_polygon_sld() {
        let sld_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<StyledLayerDescriptor version="1.0.0">
  <NamedLayer>
    <Name>buildings</Name>
    <UserStyle>
      <Name>building-style</Name>
      <Rule>
        <Name>default</Name>
        <PolygonSymbolizer>
          <Fill>
            <CssParameter name="fill">#FF0000</CssParameter>
            <CssParameter name="fill-opacity">0.8</CssParameter>
          </Fill>
          <Stroke>
            <CssParameter name="stroke">#000000</CssParameter>
            <CssParameter name="stroke-width">1.5</CssParameter>
          </Stroke>
        </PolygonSymbolizer>
      </Rule>
    </UserStyle>
  </NamedLayer>
</StyledLayerDescriptor>"#;

        let sld = parse_sld(sld_xml).unwrap();
        assert_eq!(sld.named_layers.len(), 1);
        assert_eq!(sld.named_layers[0].name, "buildings");
        assert_eq!(sld.named_layers[0].styles.len(), 1);
        assert_eq!(
            sld.named_layers[0].styles[0].name.as_deref(),
            Some("building-style")
        );

        let rule = &sld.named_layers[0].styles[0].feature_type_styles[0][0];
        assert_eq!(rule.name.as_deref(), Some("default"));
        assert_eq!(rule.symbolizers.len(), 1);

        if let Symbolizer::Polygon(ref ps) = rule.symbolizers[0] {
            let fill = ps.fill.as_ref().unwrap();
            assert_eq!(fill.color.as_deref(), Some("#FF0000"));
            assert_eq!(fill.opacity, Some(0.8));
            let stroke = ps.stroke.as_ref().unwrap();
            assert_eq!(stroke.color.as_deref(), Some("#000000"));
            assert_eq!(stroke.width, Some(1.5));
        } else {
            panic!("expected polygon symbolizer");
        }
    }

    #[test]
    fn test_parse_point_sld() {
        let sld_xml = r#"<StyledLayerDescriptor version="1.0.0">
  <NamedLayer>
    <Name>poi</Name>
    <UserStyle>
      <Name>circles</Name>
      <Rule>
        <PointSymbolizer>
          <Graphic>
            <Mark>
              <WellKnownName>circle</WellKnownName>
              <Fill>
                <CssParameter name="fill">#0000FF</CssParameter>
              </Fill>
              <Stroke>
                <CssParameter name="stroke">#FFFFFF</CssParameter>
                <CssParameter name="stroke-width">0.5</CssParameter>
              </Stroke>
            </Mark>
            <Size>12</Size>
          </Graphic>
        </PointSymbolizer>
      </Rule>
    </UserStyle>
  </NamedLayer>
</StyledLayerDescriptor>"#;

        let sld = parse_sld(sld_xml).unwrap();
        let rule = &sld.named_layers[0].styles[0].feature_type_styles[0][0];

        if let Symbolizer::Point(ref ps) = rule.symbolizers[0] {
            assert_eq!(ps.graphic.size, Some(12.0));
            let mark = ps.graphic.mark.as_ref().unwrap();
            assert_eq!(mark.well_known_name, WellKnownName::Circle);
            assert_eq!(
                mark.fill.as_ref().unwrap().color.as_deref(),
                Some("#0000FF")
            );
            assert_eq!(
                mark.stroke.as_ref().unwrap().color.as_deref(),
                Some("#FFFFFF")
            );
        } else {
            panic!("expected point symbolizer");
        }
    }

    #[test]
    fn test_parse_line_sld() {
        let sld_xml = r#"<StyledLayerDescriptor version="1.0.0">
  <NamedLayer>
    <Name>roads</Name>
    <UserStyle>
      <Name>road-style</Name>
      <Rule>
        <LineSymbolizer>
          <Stroke>
            <CssParameter name="stroke">#333333</CssParameter>
            <CssParameter name="stroke-width">3.0</CssParameter>
            <CssParameter name="stroke-dasharray">5 3</CssParameter>
          </Stroke>
        </LineSymbolizer>
      </Rule>
    </UserStyle>
  </NamedLayer>
</StyledLayerDescriptor>"#;

        let sld = parse_sld(sld_xml).unwrap();
        let rule = &sld.named_layers[0].styles[0].feature_type_styles[0][0];

        if let Symbolizer::Line(ref ls) = rule.symbolizers[0] {
            assert_eq!(ls.stroke.color.as_deref(), Some("#333333"));
            assert_eq!(ls.stroke.width, Some(3.0));
            assert_eq!(ls.stroke.dash_array.as_deref(), Some(&[5.0, 3.0][..]));
        } else {
            panic!("expected line symbolizer");
        }
    }

    #[test]
    fn test_parse_filters() {
        let sld_xml = r#"<StyledLayerDescriptor version="1.0.0" xmlns:ogc="http://www.opengis.net/ogc">
  <NamedLayer>
    <Name>places</Name>
    <UserStyle>
      <Rule>
        <ogc:Filter>
          <ogc:PropertyIsGreaterThanOrEqualTo>
            <ogc:PropertyName>pop</ogc:PropertyName>
            <ogc:Literal>1000</ogc:Literal>
          </ogc:PropertyIsGreaterThanOrEqualTo>
        </ogc:Filter>
      </Rule>
      <Rule>
        <ogc:Filter>
          <ogc:PropertyIsBetween>
            <ogc:PropertyName>pop</ogc:PropertyName>
            <ogc:LowerBoundary><ogc:Literal>0</ogc:Literal></ogc:LowerBoundary>
            <ogc:UpperBoundary><ogc:Literal>999</ogc:Literal></ogc:UpperBoundary>
          </ogc:PropertyIsBetween>
        </ogc:Filter>
      </Rule>
      <Rule>
        <ogc:Filter>
          <ogc:PropertyIsLike wildCard="*"><ogc:PropertyName>name</ogc:PropertyName></ogc:PropertyIsLike>
        </ogc:Filter>
      </Rule>
      <Rule><ElseFilter/></Rule>
      <Rule><PolygonSymbolizer/></Rule>
    </UserStyle>
  </NamedLayer>
</StyledLayerDescriptor>"#;

        let sld = parse_sld(sld_xml).unwrap();
        let rules = &sld.named_layers[0].styles[0].feature_type_styles[0];
        assert_eq!(
            rules[0].filter,
            Some(Filter::Comparison {
                property: "pop".into(),
                op: ComparisonOp::GreaterThanOrEqualTo,
                value: "1000".into(),
            })
        );
        assert_eq!(
            rules[1].filter,
            Some(Filter::Between {
                property: "pop".into(),
                lower: "0".into(),
                upper: "999".into(),
            })
        );
        assert_eq!(
            rules[2].filter,
            Some(Filter::Unsupported("PropertyIsLike".into()))
        );
        assert_eq!(rules[3].filter, Some(Filter::Else));
        assert_eq!(rules[4].filter, None);
    }

    #[test]
    fn test_parse_scale_denominators() {
        let sld_xml = r#"<StyledLayerDescriptor version="1.0.0">
  <NamedLayer>
    <Name>test</Name>
    <UserStyle>
      <Name>scaled</Name>
      <Rule>
        <MinScaleDenominator>10000</MinScaleDenominator>
        <MaxScaleDenominator>500000</MaxScaleDenominator>
        <LineSymbolizer>
          <Stroke>
            <CssParameter name="stroke">#000000</CssParameter>
          </Stroke>
        </LineSymbolizer>
      </Rule>
    </UserStyle>
  </NamedLayer>
</StyledLayerDescriptor>"#;

        let sld = parse_sld(sld_xml).unwrap();
        let rule = &sld.named_layers[0].styles[0].feature_type_styles[0][0];
        assert_eq!(rule.min_scale, Some(10000.0));
        assert_eq!(rule.max_scale, Some(500000.0));
    }

    #[test]
    fn parse_keeps_every_symbolizer_in_document_order() {
        let sld_xml = r#"<StyledLayerDescriptor version="1.0.0">
  <NamedLayer>
    <Name>roads</Name>
    <UserStyle>
      <Rule>
        <LineSymbolizer>
          <Stroke>
            <CssParameter name="stroke">#000000</CssParameter>
            <CssParameter name="stroke-width">8</CssParameter>
          </Stroke>
        </LineSymbolizer>
        <LineSymbolizer>
          <Stroke>
            <CssParameter name="stroke">#FFFF00</CssParameter>
            <CssParameter name="stroke-width">2</CssParameter>
          </Stroke>
        </LineSymbolizer>
        <TextSymbolizer>
          <Label><PropertyName>name</PropertyName></Label>
          <Fill>
            <CssParameter name="fill">#111111</CssParameter>
          </Fill>
        </TextSymbolizer>
        <PointSymbolizer>
          <Graphic>
            <Mark>
              <WellKnownName>circle</WellKnownName>
            </Mark>
            <Size>6</Size>
          </Graphic>
        </PointSymbolizer>
      </Rule>
    </UserStyle>
  </NamedLayer>
</StyledLayerDescriptor>"#;

        let sld = parse_sld(sld_xml).unwrap();
        let symbolizers = &sld.named_layers[0].styles[0].feature_type_styles[0][0].symbolizers;
        assert_eq!(symbolizers.len(), 4);
        match &symbolizers[0] {
            Symbolizer::Line(line) => assert_eq!(line.stroke.width, Some(8.0)),
            other => panic!("first symbolizer should be the wide line, got {other:?}"),
        }
        match &symbolizers[1] {
            Symbolizer::Line(line) => {
                assert_eq!(line.stroke.color.as_deref(), Some("#FFFF00"));
                assert_eq!(line.stroke.width, Some(2.0));
            }
            other => panic!("second symbolizer should be the thin line, got {other:?}"),
        }
        match &symbolizers[2] {
            Symbolizer::Text(text) => {
                assert_eq!(text.label_property, "name");
                assert_eq!(
                    text.fill.as_ref().unwrap().color.as_deref(),
                    Some("#111111")
                );
            }
            other => panic!("third symbolizer should be text, got {other:?}"),
        }
        assert!(
            matches!(symbolizers[3], Symbolizer::Point(_)),
            "point comes last even though the old parser always collected points first"
        );
    }

    fn first_style(rules: &str) -> Result<Style, Error> {
        let sld = parse_sld(&format!(
            "<StyledLayerDescriptor><NamedLayer><Name>a</Name><UserStyle>{rules}</UserStyle>\
             </NamedLayer></StyledLayerDescriptor>"
        ))?;
        Ok(sld.named_layers[0].styles[0].clone())
    }

    #[test]
    fn entities_and_cdata_in_text_are_decoded() {
        let style = first_style(
            "<Rule><Filter><PropertyIsEqualTo><PropertyName>use</PropertyName>\
             <Literal>R&amp;D &#233;<![CDATA[ <1>]]></Literal></PropertyIsEqualTo></Filter></Rule>",
        )
        .unwrap();
        assert_eq!(
            style.feature_type_styles[0][0].filter,
            Some(Filter::Comparison {
                property: "use".into(),
                op: ComparisonOp::EqualTo,
                value: "R&D \u{e9} <1>".into(),
            })
        );
    }

    #[test]
    fn rules_in_comments_are_not_parsed() {
        let style = first_style(
            "<!-- <Rule><Name>old</Name></Rule> --><Rule><Name>new<!-- x --></Name></Rule>",
        )
        .unwrap();
        let names: Vec<_> = style.rules().map(|rule| rule.name.as_deref()).collect();
        assert_eq!(names, [Some("new")]);
    }

    #[test]
    fn rules_stay_grouped_by_feature_type_style() {
        let style = first_style(
            "<FeatureTypeStyle><Rule><Name>a</Name></Rule><Rule><Name>b</Name></Rule>\
             </FeatureTypeStyle><FeatureTypeStyle><Rule><Name>c</Name></Rule></FeatureTypeStyle>",
        )
        .unwrap();
        let rule_counts: Vec<usize> = style.feature_type_styles.iter().map(Vec::len).collect();
        assert_eq!(rule_counts, [2, 1]);
    }

    #[test]
    fn a_halo_fill_is_not_the_label_fill() {
        let style = first_style(
            "<Rule><TextSymbolizer><Label><PropertyName>title</PropertyName></Label>\
             <Halo><Fill><CssParameter name=\"fill\">#FFFFFF</CssParameter></Fill></Halo>\
             <Fill><CssParameter name=\"fill\">#112233</CssParameter></Fill>\
             </TextSymbolizer></Rule>",
        )
        .unwrap();
        let Symbolizer::Text(text) = &style.feature_type_styles[0][0].symbolizers[0] else {
            panic!("expected text symbolizer");
        };
        assert_eq!(text.label_property, "title");
        assert_eq!(
            text.fill.as_ref().unwrap().color.as_deref(),
            Some("#112233")
        );
    }

    #[test]
    fn an_arithmetic_filter_is_unsupported() {
        let style = first_style(
            "<Rule><Filter><PropertyIsBetween>\
             <Div><PropertyName>pop</PropertyName><PropertyName>area</PropertyName></Div>\
             <LowerBoundary><Literal>0</Literal></LowerBoundary>\
             <UpperBoundary><Literal>9</Literal></UpperBoundary>\
             </PropertyIsBetween></Filter></Rule>",
        )
        .unwrap();
        assert_eq!(
            style.feature_type_styles[0][0].filter,
            Some(Filter::Unsupported("PropertyIsBetween".into()))
        );
    }

    #[test]
    fn unreadable_documents_are_errors() {
        let nested = "<a>".repeat(100_000);
        for xml in [
            "<StyledLayerDescriptor><NamedLayer>",
            "<StyledLayerDescriptor></NamedLayer>",
            "<StyledLayerDescriptor>&undeclared;</StyledLayerDescriptor>",
            nested.as_str(),
        ] {
            assert!(
                matches!(parse_sld(xml), Err(Error::InvalidRequest(_))),
                "{}",
                &xml[..xml.len().min(60)]
            );
        }
    }

    #[test]
    fn an_unknown_mark_name_is_an_error() {
        let point = |name: &str| {
            format!(
                "<Rule><PointSymbolizer><Graphic><Mark>{name}</Mark></Graphic></PointSymbolizer>\
                 </Rule>"
            )
        };
        for name in ["hexagon", "", "ttf://Webdings#0x0064"] {
            let rule = point(&format!("<WellKnownName>{name}</WellKnownName>"));
            assert!(
                matches!(first_style(&rule), Err(Error::InvalidRequest(_))),
                "{name}"
            );
        }
        for (name, expected) in [
            ("", WellKnownName::Square),
            ("<WellKnownName>X</WellKnownName>", WellKnownName::X),
        ] {
            let style = first_style(&point(name)).unwrap();
            let Symbolizer::Point(point) = &style.feature_type_styles[0][0].symbolizers[0] else {
                panic!("expected point symbolizer");
            };
            assert_eq!(
                point.graphic.mark.as_ref().unwrap().well_known_name,
                expected
            );
        }
    }

    #[test]
    fn values_that_are_not_numbers_are_errors() {
        for rule in [
            "<MinScaleDenominator>1:5000</MinScaleDenominator>",
            "<PolygonSymbolizer><Fill><CssParameter name=\"fill-opacity\">half</CssParameter></Fill>\
             </PolygonSymbolizer>",
            "<LineSymbolizer><Stroke><CssParameter name=\"stroke-width\"><PropertyName>lanes\
             </PropertyName></CssParameter></Stroke></LineSymbolizer>",
            "<LineSymbolizer><Stroke><CssParameter name=\"stroke-dasharray\">4 -2</CssParameter>\
             </Stroke></LineSymbolizer>",
            "<LineSymbolizer><Stroke><CssParameter name=\"stroke-dashoffset\">half</CssParameter>\
             </Stroke></LineSymbolizer>",
        ] {
            assert!(
                matches!(
                    first_style(&format!("<Rule>{rule}</Rule>")),
                    Err(Error::InvalidRequest(_))
                ),
                "{rule}"
            );
        }
    }

    #[test]
    fn a_size_over_the_limit_is_an_error() {
        let rules: [fn(&str) -> String; 5] = [
            |size| {
                format!(
                    "<TextSymbolizer><Font><CssParameter name=\"font-size\">{size}</CssParameter>\
                     </Font></TextSymbolizer>"
                )
            },
            |size| {
                format!("<PointSymbolizer><Graphic><Size>{size}</Size></Graphic></PointSymbolizer>")
            },
            |size| {
                format!(
                    "<PointSymbolizer><Graphic><Mark><Stroke><CssParameter name=\"stroke-width\">\
                     {size}</CssParameter></Stroke></Mark></Graphic></PointSymbolizer>"
                )
            },
            |size| {
                format!(
                    "<LineSymbolizer><Stroke><CssParameter name=\"stroke-width\">{size}\
                     </CssParameter></Stroke></LineSymbolizer>"
                )
            },
            |size| {
                format!(
                    "<PolygonSymbolizer><Stroke><CssParameter name=\"stroke-width\">{size}\
                     </CssParameter></Stroke></PolygonSymbolizer>"
                )
            },
        ];
        for rule in rules {
            let parsed = |size| first_style(&format!("<Rule>{}</Rule>", rule(size)));
            assert!(parsed("500").is_ok(), "{}", rule("500"));
            for size in ["500.5", "60000", "1e300"] {
                assert!(
                    matches!(parsed(size), Err(Error::InvalidRequest(_))),
                    "{}",
                    rule(size)
                );
            }
        }
    }
}
