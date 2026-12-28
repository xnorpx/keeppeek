//! Bounded XML reader and writer helpers built on `quick-xml`.

use quick_xml::{
    Reader, Writer,
    escape::resolve_xml_entity,
    events::{BytesEnd, BytesStart, BytesText, Event},
};
use std::str::FromStr;

// ponytail: bounded DOM over quick-xml covers control-plane SOAP responses without proc-macro
// codegen; switch to streaming pull parsers only if multi-megabyte SOAP responses appear.
const XML_SIZE_BYTES_MAX: usize = 2 * 1024 * 1024;
const XML_DEPTH_MAX: usize = 32;
const XML_NODE_COUNT_MAX: usize = 16_384;
const XML_ATTR_COUNT_MAX: usize = 64;

#[derive(Debug, Clone)]
pub struct Node {
    pub local: String,
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub children: Vec<Self>,
}

impl Node {
    pub fn child(&self, local_name: &str) -> Option<&Self> {
        self.children.iter().find(|child| child.local == local_name)
    }

    pub fn children_named<'a>(&'a self, local_name: &'a str) -> impl Iterator<Item = &'a Self> {
        self.children
            .iter()
            .filter(move |child| child.local == local_name)
    }

    pub fn child_text(&self, local_name: &str) -> Option<&str> {
        self.child(local_name).map(|node| node.text.trim())
    }

    pub fn child_string(&self, local_name: &str) -> String {
        self.child_text(local_name).unwrap_or_default().to_owned()
    }

    pub fn opt_child_string(&self, local_name: &str) -> Option<String> {
        self.child_text(local_name).map(str::to_owned)
    }

    pub fn child_parse<T: FromStr>(&self, local_name: &str) -> Result<Option<T>, String> {
        self.child_text(local_name)
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.parse::<T>()
                    .map_err(|_| format!("invalid value for <{local_name}>"))
            })
            .transpose()
    }

    pub fn child_parse_or_default<T: FromStr + Default>(
        &self,
        local_name: &str,
    ) -> Result<T, String> {
        Ok(self.child_parse(local_name)?.unwrap_or_default())
    }

    pub fn child_bool(&self, local_name: &str) -> Result<Option<bool>, String> {
        self.child_text(local_name)
            .filter(|s| !s.is_empty())
            .map(|s| parse_xsd_bool(s, local_name))
            .transpose()
    }

    pub fn child_bool_or_default(&self, local_name: &str) -> Result<bool, String> {
        Ok(self.child_bool(local_name)?.unwrap_or(false))
    }

    pub fn attr(&self, local_name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == local_name)
            .map(|(_, v)| v.as_str())
    }

    pub fn attr_parse<T: FromStr>(&self, local_name: &str) -> Result<Option<T>, String> {
        self.attr(local_name)
            .map(|s| {
                s.trim()
                    .parse::<T>()
                    .map_err(|_| format!("invalid attribute @{local_name}"))
            })
            .transpose()
    }

    pub fn attr_bool(&self, local_name: &str) -> Result<Option<bool>, String> {
        self.attr(local_name)
            .map(|s| parse_xsd_bool(s.trim(), local_name))
            .transpose()
    }
}

pub fn parse_xsd_bool(raw: &str, field: &str) -> Result<bool, String> {
    match raw {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(format!("invalid boolean for {field}")),
    }
}

pub const fn format_xsd_bool(val: bool) -> &'static str {
    if val { "true" } else { "false" }
}

pub fn parse_root(xml: &str) -> Result<Node, String> {
    if xml.len() > XML_SIZE_BYTES_MAX {
        return Err("XML payload exceeds maximum size".to_owned());
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut stack: Vec<Node> = Vec::with_capacity(8);
    let mut root: Option<Node> = None;
    let mut node_count = 0usize;

    loop {
        let event = reader
            .read_event()
            .map_err(|err| format!("XML parse error: {err}"))?;
        match event {
            Event::Start(elem) => {
                check_node_bounds(stack.len(), &mut node_count)?;
                stack.push(build_node(&elem)?);
            }
            Event::Empty(elem) => {
                check_node_bounds(stack.len(), &mut node_count)?;
                finish_node(build_node(&elem)?, &mut stack, &mut root)?;
            }
            Event::End(_) => {
                let node = stack
                    .pop()
                    .ok_or_else(|| "unexpected closing XML tag".to_owned())?;
                finish_node(node, &mut stack, &mut root)?;
            }
            Event::Text(raw) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(raw.as_ref());
                }
            }
            Event::CData(raw) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(raw.as_ref());
                }
            }
            Event::GeneralRef(raw) => {
                if let Some(top) = stack.last_mut() {
                    append_entity(&mut top.text, &raw)?;
                }
            }
            Event::DocType(_) => return Err("XML DOCTYPE declarations are forbidden".to_owned()),
            Event::Eof => break,
            Event::Decl(_) | Event::PI(_) | Event::Comment(_) => {}
        }
    }

    if !stack.is_empty() {
        return Err("unclosed XML element".to_owned());
    }
    root.ok_or_else(|| "empty XML document".to_owned())
}

fn check_node_bounds(depth: usize, node_count: &mut usize) -> Result<(), String> {
    if depth >= XML_DEPTH_MAX {
        return Err("XML nesting depth limit exceeded".to_owned());
    }
    *node_count += 1;
    if *node_count > XML_NODE_COUNT_MAX {
        return Err("XML node count limit exceeded".to_owned());
    }
    Ok(())
}

fn build_node(elem: &BytesStart<'_>) -> Result<Node, String> {
    let local = elem.local_name().as_ref().to_owned();
    let mut attrs = Vec::new();
    for attr in elem.attributes() {
        let attr = attr.map_err(|err| format!("invalid XML attribute: {err}"))?;
        if attrs.len() >= XML_ATTR_COUNT_MAX {
            return Err("XML attribute count limit exceeded".to_owned());
        }
        let key_qname = attr.key.as_ref();
        if key_qname == "xmlns" || key_qname.starts_with("xmlns:") {
            continue;
        }
        let attr_local = attr.key.local_name().as_ref().to_owned();
        let val = attr
            .normalized_value(quick_xml::XmlVersion::Explicit1_0)
            .map_err(|err| format!("invalid XML attribute escape: {err}"))?
            .into_owned();
        attrs.push((attr_local, val));
    }
    Ok(Node {
        local,
        attrs,
        text: String::new(),
        children: Vec::new(),
    })
}

fn finish_node(node: Node, stack: &mut [Node], root: &mut Option<Node>) -> Result<(), String> {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(node);
        Ok(())
    } else if root.is_none() {
        *root = Some(node);
        Ok(())
    } else {
        Err("multiple root XML elements".to_owned())
    }
}

fn append_entity(out: &mut String, raw: &quick_xml::events::BytesRef<'_>) -> Result<(), String> {
    if let Some(ch) = raw
        .resolve_char_ref()
        .map_err(|err| format!("invalid character reference: {err}"))?
    {
        out.push(ch);
        Ok(())
    } else if let Some(resolved) = resolve_xml_entity(raw.as_ref()) {
        out.push_str(resolved);
        Ok(())
    } else {
        Err("unknown XML entity reference".to_owned())
    }
}

pub struct XmlWriter {
    inner: Writer<Vec<u8>>,
}

impl XmlWriter {
    pub fn new() -> Self {
        Self {
            inner: Writer::new(Vec::with_capacity(256)),
        }
    }

    pub fn with_declaration() -> Result<Self, String> {
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(br#"<?xml version="1.0" encoding="utf-8"?>"#);
        Ok(Self {
            inner: Writer::new(out),
        })
    }

    pub fn empty(&mut self, tag: &str, attrs: &[(&str, &str)]) -> Result<(), String> {
        let mut start = BytesStart::new(tag);
        for &(k, v) in attrs {
            start.push_attribute((k, v));
        }
        self.inner
            .write_event(Event::Empty(start))
            .map_err(|err| err.to_string())
    }

    pub fn start(&mut self, tag: &str, attrs: &[(&str, &str)]) -> Result<(), String> {
        let mut start = BytesStart::new(tag);
        for &(k, v) in attrs {
            start.push_attribute((k, v));
        }
        self.inner
            .write_event(Event::Start(start))
            .map_err(|err| err.to_string())
    }

    pub fn end(&mut self, tag: &str) -> Result<(), String> {
        self.inner
            .write_event(Event::End(BytesEnd::new(tag)))
            .map_err(|err| err.to_string())
    }

    pub fn text_elem(&mut self, tag: &str, text: &str) -> Result<(), String> {
        self.text_elem_attrs(tag, &[], text)
    }

    pub fn text_elem_attrs(
        &mut self,
        tag: &str,
        attrs: &[(&str, &str)],
        text: &str,
    ) -> Result<(), String> {
        self.start(tag, attrs)?;
        if !text.is_empty() {
            self.inner
                .write_event(Event::Text(BytesText::new(text)))
                .map_err(|err| err.to_string())?;
        }
        self.end(tag)
    }

    pub fn finish(self) -> Result<String, String> {
        String::from_utf8(self.inner.into_inner()).map_err(|err| err.to_string())
    }
}
