//! Internal bounded XML element tree shared by SOAP framing and event parsers.

use std::{borrow::Cow, collections::BTreeMap};

pub use ::xml::{
    attribute::Attribute,
    name::Name,
    namespace::Namespace,
    reader::{ParserConfig, XmlEvent},
    writer::{EmitterConfig, EventWriter, XmlEvent as WriteEvent},
};

const SOAP_XML_BYTES_MAX: usize = 2 * 1024 * 1024;
const SOAP_XML_DEPTH_MAX: usize = 32;
const SOAP_XML_NODES_MAX: usize = 16_384;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Element {
    pub prefix: Option<String>,
    pub namespace: Option<String>,
    pub namespaces: Option<Namespace>,
    pub name: String,
    pub attributes: BTreeMap<String, String>,
    pub children: Vec<XMLNode>,
}

impl Element {
    pub fn new(name: &str) -> Self {
        Self {
            prefix: None,
            namespace: None,
            namespaces: None,
            name: name.to_owned(),
            attributes: BTreeMap::new(),
            children: Vec::new(),
        }
    }

    pub fn get_child(&self, name: &str) -> Option<&Self> {
        self.children.iter().find_map(|node| match node {
            XMLNode::Element(el) if el.name == name => Some(el),
            _ => None,
        })
    }

    pub fn get_text(&self) -> Option<Cow<'_, str>> {
        let mut text_iter = self.children.iter().filter_map(|node| match node {
            XMLNode::Text(s) | XMLNode::CData(s) => Some(s.as_str()),
            _ => None,
        });
        let first = text_iter.next()?;
        let Some(second) = text_iter.next() else {
            return Some(Cow::Borrowed(first));
        };
        let mut combined = String::with_capacity(first.len() + second.len());
        combined.push_str(first);
        combined.push_str(second);
        for part in text_iter {
            combined.push_str(part);
        }
        Some(Cow::Owned(combined))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XMLNode {
    Element(Element),
    Comment(String),
    CData(String),
    Text(String),
    ProcessingInstruction(String, Option<String>),
}

impl XMLNode {
    pub const fn as_element(&self) -> Option<&Element> {
        match self {
            Self::Element(el) => Some(el),
            _ => None,
        }
    }

    pub const fn as_mut_element(&mut self) -> Option<&mut Element> {
        match self {
            Self::Element(el) => Some(el),
            _ => None,
        }
    }
}

pub fn parse_soap_element(xml: &str) -> Result<Element, ()> {
    if xml.len() > SOAP_XML_BYTES_MAX {
        return Err(());
    }
    let reader = soap_parser_config().create_reader(xml.as_bytes());
    let mut stack: Vec<Element> = Vec::with_capacity(8);
    let mut root: Option<Element> = None;
    let mut nodes = 0usize;

    for event in reader {
        match event.map_err(|_| ())? {
            XmlEvent::StartElement {
                name,
                attributes,
                namespace,
            } => {
                if stack.len() >= SOAP_XML_DEPTH_MAX || nodes >= SOAP_XML_NODES_MAX {
                    return Err(());
                }
                nodes += 1;
                stack.push(build_soap_start(name, attributes, namespace));
            }
            XmlEvent::EndElement { .. } => {
                let elem = stack.pop().ok_or(())?;
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(XMLNode::Element(elem));
                } else if root.replace(elem).is_some() {
                    return Err(());
                }
            }
            XmlEvent::Characters(text) | XmlEvent::Whitespace(text) => {
                push_child_node(&mut stack, &mut nodes, XMLNode::Text(text))?;
            }
            XmlEvent::CData(text) => {
                push_child_node(&mut stack, &mut nodes, XMLNode::CData(text))?;
            }
            XmlEvent::Doctype { .. } => return Err(()),
            XmlEvent::StartDocument { .. }
            | XmlEvent::EndDocument
            | XmlEvent::Comment(_)
            | XmlEvent::ProcessingInstruction { .. } => {}
        }
    }

    if !stack.is_empty() {
        return Err(());
    }
    root.ok_or(())
}

fn soap_parser_config() -> ParserConfig {
    ParserConfig::new()
        .trim_whitespace(false)
        .whitespace_to_characters(true)
        .cdata_to_characters(false)
        .ignore_comments(true)
        .coalesce_characters(true)
        .max_name_length(256)
        .max_attributes(64)
        .max_attribute_length(4096)
        .max_data_length(256 * 1024)
        .max_entity_expansion_depth(1)
        .max_entity_expansion_length(4096)
}

fn build_soap_start(
    name: ::xml::name::OwnedName,
    attributes: Vec<::xml::attribute::OwnedAttribute>,
    namespace: Namespace,
) -> Element {
    let attrs = attributes
        .into_iter()
        .map(|attr| {
            let key = match attr.name.prefix {
                Some(prefix) => format!("{prefix}:{}", attr.name.local_name),
                None => attr.name.local_name,
            };
            (key, attr.value)
        })
        .collect();
    Element {
        prefix: name.prefix,
        namespace: name.namespace,
        namespaces: Some(namespace),
        name: name.local_name,
        attributes: attrs,
        children: Vec::new(),
    }
}

fn push_child_node(stack: &mut [Element], nodes: &mut usize, child: XMLNode) -> Result<(), ()> {
    if let Some(parent) = stack.last_mut() {
        *nodes += 1;
        if *nodes > SOAP_XML_NODES_MAX {
            return Err(());
        }
        parent.children.push(child);
    }
    Ok(())
}

pub fn write_soap_element(element: &Element) -> Result<String, String> {
    let config = EmitterConfig {
        write_document_declaration: true,
        perform_indent: false,
        perform_escaping: true,
        autopad_comments: false,
        cdata_to_characters: false,
        ..EmitterConfig::new()
    };
    let mut writer = EventWriter::new_with_config(Vec::with_capacity(256), config);
    let mut scopes = Vec::with_capacity(8);
    write_node(&mut writer, element, &mut scopes)?;
    String::from_utf8(writer.into_inner()).map_err(|err| err.to_string())
}

fn write_node<'a>(
    writer: &mut EventWriter<Vec<u8>>,
    element: &'a Element,
    scopes: &mut Vec<Option<&'a Namespace>>,
) -> Result<(), String> {
    if scopes.len() >= SOAP_XML_DEPTH_MAX {
        return Err("SOAP XML depth limit exceeded".to_owned());
    }
    let attrs = element.attributes.iter().map(|(k, v)| Attribute {
        name: Name::local(k),
        value: v,
    });
    let decls = element
        .namespaces
        .iter()
        .flat_map(Namespace::iter)
        .filter(|(prefix, uri)| {
            !matches!(*prefix, "xml" | "xmlns")
                && scopes
                    .iter()
                    .rev()
                    .flatten()
                    .find_map(|scope| scope.get(prefix))
                    .unwrap_or("")
                    != *uri
        })
        .map(|(prefix, uri)| Attribute {
            name: Name {
                local_name: if prefix.is_empty() { "xmlns" } else { prefix },
                namespace: None,
                prefix: (!prefix.is_empty()).then_some("xmlns"),
            },
            value: uri,
        });
    let elem_name = Name {
        local_name: &element.name,
        namespace: element.namespace.as_deref(),
        prefix: element.prefix.as_deref(),
    };
    writer
        .write(WriteEvent::StartElement {
            name: elem_name,
            attributes: Cow::Owned(attrs.chain(decls).collect()),
            namespace: Cow::Owned(Namespace::empty()),
        })
        .map_err(|err| err.to_string())?;
    scopes.push(element.namespaces.as_ref());
    for child in &element.children {
        match child {
            XMLNode::Element(child_el) => write_node(writer, child_el, scopes)?,
            XMLNode::Text(text) => writer
                .write(WriteEvent::Characters(text))
                .map_err(|err| err.to_string())?,
            XMLNode::CData(text) => writer
                .write(WriteEvent::CData(text))
                .map_err(|err| err.to_string())?,
            XMLNode::Comment(text) => writer
                .write(WriteEvent::Comment(text))
                .map_err(|err| err.to_string())?,
            XMLNode::ProcessingInstruction(name, data) => writer
                .write(WriteEvent::ProcessingInstruction {
                    name,
                    data: data.as_deref(),
                })
                .map_err(|err| err.to_string())?,
        }
    }
    let _ = scopes.pop();
    writer
        .write(WriteEvent::EndElement {
            name: Some(elem_name),
        })
        .map_err(|err| err.to_string())
}
