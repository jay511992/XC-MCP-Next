use quick_xml::events::Event;
use quick_xml::Reader;
use quick_xml::XmlVersion;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use xcmcp_core::{ErrorKind, RetrySafety, ToolError};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct XmlNode {
    pub tag: String,
    pub text: String,
    pub attrs: BTreeMap<String, String>,
    pub children: Vec<XmlNode>,
}

impl XmlNode {
    pub fn new(tag: impl Into<String>) -> Self {
        Self {
            tag: tag.into(),
            ..Self::default()
        }
    }

    pub fn attr(&self, name: &str) -> &str {
        self.attrs.get(name).map(String::as_str).unwrap_or("")
    }

    pub fn attr_or<'a>(&'a self, name: &str, default: &'a str) -> &'a str {
        self.attrs.get(name).map(String::as_str).unwrap_or(default)
    }

    pub fn find(&self, name: &str) -> Option<&Self> {
        self.children.iter().find(|child| child.tag == name)
    }

    pub fn find_mut(&mut self, name: &str) -> Option<&mut Self> {
        self.children.iter_mut().find(|child| child.tag == name)
    }

    pub fn ensure(&mut self, name: &str) -> &mut Self {
        if let Some(index) = self.children.iter().position(|child| child.tag == name) {
            return &mut self.children[index];
        }
        self.children.push(Self::new(name));
        self.children.last_mut().expect("just inserted")
    }

    pub fn attributes(&self) -> Value {
        let mut fields = Map::new();
        for (key, value) in &self.attrs {
            fields.insert(key.clone(), Value::String(value.clone()));
        }
        Value::Object(fields)
    }

    pub fn dump(&self) -> String {
        let mut output = String::from("<");
        output.push_str(&self.tag);
        for (key, value) in &self.attrs {
            output.push(' ');
            output.push_str(key);
            output.push_str("=\"");
            output.push_str(&escape_xml(value));
            output.push('"');
        }
        if self.children.is_empty() && self.text.is_empty() {
            output.push_str("/>");
            return output;
        }
        output.push('>');
        output.push_str(&escape_xml(&self.text));
        for child in &self.children {
            output.push_str(&child.dump());
        }
        output.push_str("</");
        output.push_str(&self.tag);
        output.push('>');
        output
    }
}

pub(super) fn parse_xml(bytes: &[u8], fragment: bool) -> Result<XmlNode, ToolError> {
    let mut input = super::decode_text(bytes)?.text;
    if let Some(declaration) = input.strip_prefix("<?xml") {
        let end = declaration
            .find("?>")
            .ok_or_else(|| invalid("Invalid XML declaration"))?;
        input.drain(..end + 5);
    }
    if fragment {
        input = format!("<xcmcp_fragment>{input}</xcmcp_fragment>");
    }

    let mut reader = Reader::from_str(&input);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = true;
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut roots = Vec::new();
    let mut count = 0usize;

    loop {
        let event = reader.read_event().map_err(|_| invalid("Malformed XML"))?;
        match event {
            Event::Start(start) => {
                count += 1;
                if count > 100_000 || stack.len() >= 128 {
                    return Err(invalid("XML nesting or node count exceeds the limit"));
                }
                stack.push(read_element(&reader, &start)?);
            }
            Event::Empty(start) => {
                count += 1;
                if count > 100_000 || stack.len() >= 128 {
                    return Err(invalid("XML nesting or node count exceeds the limit"));
                }
                attach(read_element(&reader, &start)?, &mut stack, &mut roots)?;
            }
            Event::End(_) => {
                let node = stack.pop().ok_or_else(|| invalid("Invalid XML nesting"))?;
                attach(node, &mut stack, &mut roots)?;
            }
            Event::Text(text) => {
                if let Some(node) = stack.last_mut() {
                    node.text.push_str(
                        &text
                            .xml_content(XmlVersion::Implicit1_0)
                            .map_err(|_| invalid("Invalid XML text"))?,
                    );
                }
            }
            Event::CData(text) => {
                if let Some(node) = stack.last_mut() {
                    node.text.push_str(
                        &text
                            .xml_content(XmlVersion::Implicit1_0)
                            .map_err(|_| invalid("Invalid XML CDATA"))?,
                    );
                }
            }
            Event::GeneralRef(reference) => {
                if let Some(node) = stack.last_mut() {
                    let value = match reference
                        .resolve_char_ref()
                        .map_err(|_| invalid("Invalid XML character reference"))?
                    {
                        Some(character) => character.to_string(),
                        None => quick_xml::escape::resolve_predefined_entity(
                            &reference
                                .decode()
                                .map_err(|_| invalid("Invalid XML entity reference"))?,
                        )
                        .ok_or_else(|| invalid("Unknown XML entity reference"))?
                        .to_owned(),
                    };
                    node.text.push_str(&value);
                }
            }
            Event::DocType(_) => return Err(invalid("XML DTD is prohibited")),
            Event::Eof => break,
            Event::Decl(_) | Event::PI(_) | Event::Comment(_) => {}
        }
    }

    if !stack.is_empty() || roots.len() != 1 {
        return Err(invalid("Malformed XML (expected exactly one root)"));
    }
    Ok(roots.pop().expect("one root"))
}

fn read_element(
    reader: &Reader<&[u8]>,
    start: &quick_xml::events::BytesStart<'_>,
) -> Result<XmlNode, ToolError> {
    let mut node = XmlNode::new(
        reader
            .decoder()
            .decode(start.name().as_ref())
            .map_err(|_| invalid("Invalid XML element name"))?
            .into_owned(),
    );
    for attribute in start.attributes().with_checks(true) {
        let attribute = attribute.map_err(|_| invalid("Invalid XML attribute"))?;
        let name = reader
            .decoder()
            .decode(attribute.key.as_ref())
            .map_err(|_| invalid("Invalid XML attribute name"))?
            .into_owned();
        let value = attribute
            .decoded_and_normalized_value(XmlVersion::Implicit1_0, reader.decoder())
            .map_err(|_| invalid("Invalid XML attribute value"))?
            .into_owned();
        node.attrs.insert(name, value);
    }
    Ok(node)
}

fn attach(node: XmlNode, stack: &mut [XmlNode], roots: &mut Vec<XmlNode>) -> Result<(), ToolError> {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(node);
    } else {
        if !roots.is_empty() {
            return Err(invalid("Multiple XML roots"));
        }
        roots.push(node);
    }
    Ok(())
}

pub(super) fn escape_xml(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '"' => result.push_str("&quot;"),
            '\r' => result.push_str("&#13;"),
            '\n' => result.push_str("&#10;"),
            '\t' => result.push_str("&#9;"),
            _ => result.push(ch),
        }
    }
    result
}

fn invalid(message: &str) -> ToolError {
    ToolError::new(ErrorKind::InvalidInput, message, RetrySafety::NotRetryable)
}
