use crate::Error;
use serde_json::{Number, Value, json};

pub fn cql2_text_to_json(text: &str) -> Result<Value, Error> {
    let mut parser = Parser {
        tokens: tokens(text)?,
        position: 0,
        depth: 0,
    };
    let filter = parser.boolean_expression()?;
    match parser.peek() {
        None => Ok(filter),
        Some(token) => Err(refused(format!("unexpected {}", token.shown()))),
    }
}

fn refused(reason: impl std::fmt::Display) -> Error {
    Error::InvalidRequest(format!("filter: {reason}"))
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Word(String),
    QuotedName(String),
    Text(String),
    Number(Number),
    Symbol(&'static str),
}

impl Token {
    fn shown(&self) -> String {
        match self {
            Token::Word(word) => word.clone(),
            Token::QuotedName(name) => format!("\"{name}\""),
            Token::Text(text) => format!("'{text}'"),
            Token::Number(number) => number.to_string(),
            Token::Symbol(symbol) => symbol.to_string(),
        }
    }
}

const SYMBOLS: [&str; 9] = ["<>", "<=", ">=", "<", ">", "=", "(", ")", ","];

fn tokens(text: &str) -> Result<Vec<Token>, Error> {
    let mut tokens = Vec::new();
    let mut rest = text.trim_start();
    while let Some(first) = rest.chars().next() {
        let (token, length) = if let Some(symbol) = SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
            (Token::Symbol(symbol), symbol.len())
        } else if first == '\'' {
            character_literal(rest)?
        } else if first == '"' {
            let end = rest[1..]
                .find('"')
                .ok_or_else(|| refused("a double quote is not closed"))?;
            (Token::QuotedName(rest[1..=end].to_string()), end + 2)
        } else if first.is_ascii_digit() || matches!(first, '+' | '-' | '.') {
            numeric_literal(rest)?
        } else if is_name_start(first) {
            let end = rest
                .find(|c: char| !(is_name_start(c) || c.is_numeric() || c == '.'))
                .unwrap_or(rest.len());
            (Token::Word(rest[..end].to_string()), end)
        } else {
            return Err(refused(format!("unexpected {first}")));
        };
        tokens.push(token);
        rest = rest[length..].trim_start();
    }
    Ok(tokens)
}

fn is_name_start(character: char) -> bool {
    character.is_alphabetic() || matches!(character, '_' | ':')
}

const CONTROL_ESCAPES: [(char, char); 7] = [
    ('a', '\u{7}'),
    ('b', '\u{8}'),
    ('t', '\t'),
    ('n', '\n'),
    ('v', '\u{b}'),
    ('f', '\u{c}'),
    ('r', '\r'),
];

fn character_literal(rest: &str) -> Result<(Token, usize), Error> {
    let mut literal = String::new();
    let mut characters = rest.char_indices().skip(1).peekable();
    while let Some((index, character)) = characters.next() {
        match character {
            '\'' => match characters.next_if(|(_, next)| *next == '\'') {
                Some(_) => literal.push('\''),
                None => return Ok((Token::Text(literal), index + 1)),
            },
            '\\' => {
                let Some((_, escaped)) = characters.next() else {
                    break;
                };
                if escaped == '\'' {
                    literal.push('\'');
                } else if let Some((_, control)) =
                    CONTROL_ESCAPES.iter().find(|(name, _)| *name == escaped)
                {
                    literal.push(*control);
                } else {
                    // LIKE patterns read \% \_ and \\ themselves
                    literal.extend(['\\', escaped]);
                }
            }
            _ => literal.push(character),
        }
    }
    Err(refused("a single quote is not closed"))
}

fn numeric_literal(rest: &str) -> Result<(Token, usize), Error> {
    let mut previous = ' ';
    let end = rest
        .char_indices()
        .find(|(index, character)| {
            let continues = character.is_ascii_alphanumeric()
                || *character == '.'
                || matches!(character, '+' | '-')
                    && (*index == 0 || previous.eq_ignore_ascii_case(&'e'));
            previous = *character;
            !continues
        })
        .map_or(rest.len(), |(index, _)| index);
    let literal = &rest[..end];
    let not_a_number = || refused(format!("{literal} is not a number"));
    let number = match literal.parse::<i64>() {
        Ok(integer) => Number::from(integer),
        Err(_) => literal
            .parse::<f64>()
            .ok()
            .and_then(Number::from_f64)
            .ok_or_else(not_a_number)?,
    };
    Ok((Token::Number(number), end))
}

const RESERVED_WORDS: [&str; 10] = [
    "AND", "OR", "NOT", "IN", "LIKE", "BETWEEN", "IS", "NULL", "TRUE", "FALSE",
];
const COMPARISON_SYMBOLS: [&str; 6] = ["=", "<>", "<", ">", "<=", ">="];
const SPATIAL_FUNCTIONS: [&str; 3] = ["s_intersects", "s_within", "s_contains"];

// serde_json reads at most 128 levels, and one parenthesis becomes up to six of them
const MAX_DEPTH: usize = 20;

struct Parser {
    tokens: Vec<Token>,
    position: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position)
    }

    fn take_symbol(&mut self, symbol: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Symbol(next)) if *next == symbol);
        self.position += usize::from(found);
        found
    }

    fn take_keyword(&mut self, keyword: &str) -> bool {
        let found =
            matches!(self.peek(), Some(Token::Word(word)) if word.eq_ignore_ascii_case(keyword));
        self.position += usize::from(found);
        found
    }

    fn unexpected(&self, expected: &str) -> Error {
        let found = self
            .peek()
            .map_or_else(|| "the end of the filter".to_string(), Token::shown);
        refused(format!("expected {expected}, got {found}"))
    }

    fn expect_symbol(&mut self, symbol: &str) -> Result<(), Error> {
        if self.take_symbol(symbol) {
            return Ok(());
        }
        Err(self.unexpected(symbol))
    }

    fn expect_keyword(&mut self, keyword: &str) -> Result<(), Error> {
        if self.take_keyword(keyword) {
            return Ok(());
        }
        Err(self.unexpected(keyword))
    }

    fn nested(&mut self, inner: fn(&mut Self) -> Result<Value, Error>) -> Result<Value, Error> {
        if self.depth == MAX_DEPTH {
            return Err(refused(format!("nested more than {MAX_DEPTH} levels deep")));
        }
        self.depth += 1;
        let value = inner(self)?;
        self.depth -= 1;
        Ok(value)
    }

    fn boolean_expression(&mut self) -> Result<Value, Error> {
        self.joined("OR", Self::boolean_term)
    }

    fn boolean_term(&mut self) -> Result<Value, Error> {
        self.joined("AND", Self::boolean_factor)
    }

    fn joined(
        &mut self,
        keyword: &str,
        operand: fn(&mut Self) -> Result<Value, Error>,
    ) -> Result<Value, Error> {
        let first = operand(self)?;
        let mut operands = vec![first];
        while self.take_keyword(keyword) {
            operands.push(operand(self)?);
        }
        if operands.len() == 1 {
            return Ok(operands.remove(0));
        }
        Ok(json!({"op": keyword.to_ascii_lowercase(), "args": operands}))
    }

    fn boolean_factor(&mut self) -> Result<Value, Error> {
        if self.take_keyword("NOT") {
            return Ok(negated(self.boolean_primary()?));
        }
        self.boolean_primary()
    }

    fn boolean_primary(&mut self) -> Result<Value, Error> {
        if self.take_symbol("(") {
            let expression = self.nested(Self::boolean_expression)?;
            self.expect_symbol(")")?;
            return Ok(expression);
        }
        if let Some(function) = self.function_name() {
            return self.spatial_predicate(&function);
        }
        self.comparison_predicate()
    }

    fn function_name(&self) -> Option<String> {
        match (self.peek(), self.tokens.get(self.position + 1)) {
            (Some(Token::Word(name)), Some(Token::Symbol("("))) => Some(name.to_ascii_lowercase()),
            _ => None,
        }
    }

    fn spatial_predicate(&mut self, function: &str) -> Result<Value, Error> {
        if !SPATIAL_FUNCTIONS.contains(&function) {
            return Err(refused(format!("{function}() is not supported")));
        }
        self.position += 1;
        self.expect_symbol("(")?;
        let property = self.property()?;
        self.expect_symbol(",")?;
        let geometry = self.geometry()?;
        self.expect_symbol(")")?;
        Ok(json!({"op": function, "args": [property, geometry]}))
    }

    fn property(&mut self) -> Result<Value, Error> {
        let name = match self.peek() {
            Some(Token::QuotedName(name)) => name.clone(),
            Some(Token::Word(word)) if !is_reserved(word) && self.function_name().is_none() => {
                word.clone()
            }
            _ => return Err(self.unexpected("a property name")),
        };
        self.position += 1;
        Ok(json!({"property": name}))
    }

    fn comparison_predicate(&mut self) -> Result<Value, Error> {
        let property = self.property()?;
        if let Some(Token::Symbol(symbol)) = self.peek()
            && COMPARISON_SYMBOLS.contains(symbol)
        {
            let symbol = *symbol;
            self.position += 1;
            return Ok(json!({"op": symbol, "args": [property, self.scalar()?]}));
        }
        if self.take_keyword("IS") {
            let is_negated = self.take_keyword("NOT");
            self.expect_keyword("NULL")?;
            let is_null = json!({"op": "isNull", "args": [property]});
            return Ok(if is_negated {
                negated(is_null)
            } else {
                is_null
            });
        }
        let is_negated = self.take_keyword("NOT");
        let predicate = if self.take_keyword("LIKE") {
            let Some(Token::Text(pattern)) = self.peek().cloned() else {
                return Err(self.unexpected("a pattern in single quotes"));
            };
            self.position += 1;
            json!({"op": "like", "args": [property, pattern]})
        } else if self.take_keyword("BETWEEN") {
            let low = self.number()?;
            self.expect_keyword("AND")?;
            json!({"op": "between", "args": [property, low, self.number()?]})
        } else if self.take_keyword("IN") {
            json!({"op": "in", "args": [property, self.list(Self::scalar)?]})
        } else {
            return Err(self.unexpected("a comparison"));
        };
        Ok(if is_negated {
            negated(predicate)
        } else {
            predicate
        })
    }

    fn scalar(&mut self) -> Result<Value, Error> {
        if let Some(function) = self.function_name() {
            return Err(refused(format!("{function}() is not supported")));
        }
        let value = match self.peek() {
            Some(Token::Text(text)) => json!(text.replace("\\\\", "\\")),
            Some(Token::Number(number)) => json!(number),
            Some(Token::Word(word)) if word.eq_ignore_ascii_case("TRUE") => json!(true),
            Some(Token::Word(word)) if word.eq_ignore_ascii_case("FALSE") => json!(false),
            _ => return Err(self.unexpected("a text, number or boolean literal")),
        };
        self.position += 1;
        Ok(value)
    }

    fn number(&mut self) -> Result<Value, Error> {
        let Some(Token::Number(number)) = self.peek().cloned() else {
            return Err(self.unexpected("a number"));
        };
        self.position += 1;
        Ok(Value::Number(number))
    }

    fn list(&mut self, item: fn(&mut Self) -> Result<Value, Error>) -> Result<Value, Error> {
        self.expect_symbol("(")?;
        let mut items = vec![item(self)?];
        while self.take_symbol(",") {
            items.push(item(self)?);
        }
        self.expect_symbol(")")?;
        Ok(Value::Array(items))
    }

    fn position(&mut self) -> Result<Value, Error> {
        let mut position = vec![self.number()?, self.number()?];
        if matches!(self.peek(), Some(Token::Number(_))) {
            position.push(self.number()?);
        }
        Ok(Value::Array(position))
    }

    fn point(&mut self) -> Result<Value, Error> {
        self.expect_symbol("(")?;
        let position = self.position()?;
        self.expect_symbol(")")?;
        Ok(position)
    }

    fn points(&mut self) -> Result<Value, Error> {
        self.list(Self::point)
    }

    fn line(&mut self) -> Result<Value, Error> {
        self.list(Self::position)
    }

    fn lines(&mut self) -> Result<Value, Error> {
        self.list(Self::line)
    }

    fn polygons(&mut self) -> Result<Value, Error> {
        self.list(Self::lines)
    }

    fn nested_geometry(&mut self) -> Result<Value, Error> {
        self.nested(Self::geometry)
    }

    fn geometry(&mut self) -> Result<Value, Error> {
        let Some(Token::Word(tag)) = self.peek().cloned() else {
            return Err(self.unexpected("a geometry literal"));
        };
        if self.take_keyword("BBOX") {
            return Ok(json!({"bbox": self.list(Self::number)?}));
        }
        if self.take_keyword("GEOMETRYCOLLECTION") {
            self.take_keyword("Z");
            let geometries = self.list(Self::nested_geometry)?;
            return Ok(json!({"type": "GeometryCollection", "geometries": geometries}));
        }
        type CoordinateParser = fn(&mut Parser) -> Result<Value, Error>;
        let tagged: [(&str, CoordinateParser); 6] = [
            ("Point", Self::point),
            ("LineString", Self::line),
            ("Polygon", Self::lines),
            ("MultiPoint", Self::points),
            ("MultiLineString", Self::lines),
            ("MultiPolygon", Self::polygons),
        ];
        let Some((geometry_type, coordinates)) = tagged
            .into_iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&tag))
        else {
            return Err(self.unexpected("a geometry literal"));
        };
        self.position += 1;
        self.take_keyword("Z");
        Ok(json!({"type": geometry_type, "coordinates": coordinates(self)?}))
    }
}

fn is_reserved(word: &str) -> bool {
    RESERVED_WORDS
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(word))
}

fn negated(filter: Value) -> Value {
    json!({"op": "not", "args": [filter]})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_json(text: &str, expected: Value) {
        assert_eq!(cql2_text_to_json(text).unwrap(), expected, "{text}");
    }

    #[test]
    fn comparisons_become_the_json_of_the_specification() {
        let city = json!({"property": "city"});
        for (text, expected) in [
            (
                "city='Toronto'",
                json!({"op": "=", "args": [city, "Toronto"]}),
            ),
            (
                "\"city\" <> 'Toronto'",
                json!({"op": "<>", "args": [city, "Toronto"]}),
            ),
            ("city<=-1.5e3", json!({"op": "<=", "args": [city, -1500.0]})),
            ("city > 9", json!({"op": ">", "args": [city, 9]})),
            ("city = TRUE", json!({"op": "=", "args": [city, true]})),
            (
                "city LIKE 'Tor%'",
                json!({"op": "like", "args": [city, "Tor%"]}),
            ),
            (
                "city between 100.0 and 150",
                json!({"op": "between", "args": [city, 100.0, 150]}),
            ),
            (
                "city IN ('Toronto', 'Tokyo')",
                json!({"op": "in", "args": [city, ["Toronto", "Tokyo"]]}),
            ),
            (
                "city NOT IN (1,2)",
                json!({"op": "not", "args": [{"op": "in", "args": [city, [1, 2]]}]}),
            ),
            (
                "city IS NOT NULL",
                json!({"op": "not", "args": [{"op": "isNull", "args": [city]}]}),
            ),
        ] {
            assert_json(text, expected);
        }
    }

    #[test]
    fn and_binds_tighter_than_or_and_not_tighter_than_both() {
        let equals = |name: &str| json!({"op": "=", "args": [{"property": name}, 1]});
        assert_json(
            "a=1 OR NOT b=1 AND c=1",
            json!({"op": "or", "args": [
                equals("a"),
                {"op": "and", "args": [{"op": "not", "args": [equals("b")]}, equals("c")]},
            ]}),
        );
        assert_json(
            "(a=1 or b=1) and c=1",
            json!({"op": "and", "args": [
                {"op": "or", "args": [equals("a"), equals("b")]},
                equals("c"),
            ]}),
        );
    }

    #[test]
    fn character_literals_are_unescaped() {
        for (literal, expected) in [
            ("'it''s'", "it's"),
            (r"'it\'s'", "it's"),
            (r"'a\tb'", "a\tb"),
            (r"'a\\b'", r"a\b"),
            ("'Zürich'", "Zürich"),
        ] {
            assert_json(
                &format!("name = {literal}"),
                json!({"op": "=", "args": [{"property": "name"}, expected]}),
            );
        }
        assert_json(
            r"name LIKE '50\%\\'",
            json!({"op": "like", "args": [{"property": "name"}, r"50\%\\"]}),
        );
    }

    #[test]
    fn geometry_literals_become_geojson() {
        for (literal, expected) in [
            ("BBOX(1,2,3,4)", json!({"bbox": [1, 2, 3, 4]})),
            (
                "POINT(7.4 43.7)",
                json!({"type": "Point", "coordinates": [7.4, 43.7]}),
            ),
            (
                "POINT Z(7 43 10)",
                json!({"type": "Point", "coordinates": [7, 43, 10]}),
            ),
            (
                "polygon((0 0, 1 0, 1 1, 0 0))",
                json!({"type": "Polygon", "coordinates": [[[0, 0], [1, 0], [1, 1], [0, 0]]]}),
            ),
            (
                "MULTIPOINT((0 0),(1 1))",
                json!({"type": "MultiPoint", "coordinates": [[0, 0], [1, 1]]}),
            ),
            (
                "GEOMETRYCOLLECTION(POINT(0 0),LINESTRING(0 0,1 1))",
                json!({"type": "GeometryCollection", "geometries": [
                    {"type": "Point", "coordinates": [0, 0]},
                    {"type": "LineString", "coordinates": [[0, 0], [1, 1]]},
                ]}),
            ),
        ] {
            assert_json(
                &format!("S_INTERSECTS(geometry, {literal})"),
                json!({"op": "s_intersects", "args": [{"property": "geometry"}, expected]}),
            );
        }
    }

    #[test]
    fn what_cannot_be_evaluated_is_an_error() {
        let deep = format!("{}a=1{}", "(".repeat(5000), ")".repeat(5000));
        for text in [
            "",
            "city",
            "city =",
            "city = 'Toronto",
            "city = 'a' 'b'",
            "city = other",
            "5 = city",
            "city + 1 = 2",
            "city = 1 + 1",
            "TRUE",
            "updated > DATE('2020-01-01')",
            "updated > TIMESTAMP('2020-01-01T00:00:00Z')",
            "T_AFTER(updated, DATE('2020-01-01'))",
            "CASEI(city) = 'toronto'",
            "city LIKE CASEI('toronto')",
            "city BETWEEN 'a' AND 'b'",
            "city IN ()",
            "avg(city) = 1",
            "S_TOUCHES(geometry, POINT(0 0))",
            "S_INTERSECTS(POINT(0 0), geometry)",
            "S_INTERSECTS(geometry, POINT(0))",
            "S_INTERSECTS(geometry, POINT(0 0 0 0))",
            "S_INTERSECTS(geometry, CIRCLE(0 0))",
            "NOT",
            "a=1 AND",
            "a=1 b=2",
            "a=1e999",
            "a=1x",
            "a=1;b=2",
            &deep,
        ] {
            assert!(
                matches!(cql2_text_to_json(text), Err(Error::InvalidRequest(_))),
                "{text}"
            );
        }
    }
}
