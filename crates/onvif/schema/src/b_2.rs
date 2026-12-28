//! WS-BaseNotification 1.3 subscription management types (`http://docs.oasis-open.org/wsn/b-2`).

use crate::{
    transport::{XmlDeserialize, XmlSerialize},
    xml::{XmlWriter, parse_root},
    xsd::{DateTime, Duration},
};

pub const WSNT_NS: &str = "http://docs.oasis-open.org/wsn/b-2";

pub type CurrentTime = DateTime;
pub type TerminationTime = DateTime;

#[derive(Clone, PartialEq, Debug)]
pub enum AbsoluteOrRelativeTimeType {
    DateTime(DateTime),
    Duration(Duration),
    __Unknown__(String),
}

impl Default for AbsoluteOrRelativeTimeType {
    fn default() -> Self {
        Self::Duration(Duration::default())
    }
}

impl AbsoluteOrRelativeTimeType {
    pub(crate) fn format_wire(&self) -> String {
        match self {
            Self::DateTime(dt) => dt.to_string(),
            Self::Duration(dur) => dur.to_string(),
            Self::__Unknown__(raw) => raw.clone(),
        }
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct TopicExpressionType {
    pub dialect: String,
    pub inner_text: String,
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct FilterType {
    pub topic_expression: Option<TopicExpressionType>,
}

impl FilterType {
    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        w.start(tag, &[])?;
        if let Some(ref te) = self.topic_expression {
            w.text_elem_attrs(
                "wsnt:TopicExpression",
                &[("Dialect", te.dialect.as_str())],
                &te.inner_text,
            )?;
        }
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Renew {
    pub termination_time: AbsoluteOrRelativeTimeType,
}

impl XmlSerialize for Renew {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start("wsnt:Renew", &[("xmlns:wsnt", WSNT_NS)])?;
        w.text_elem("wsnt:TerminationTime", &self.termination_time.format_wire())?;
        w.end("wsnt:Renew")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct RenewResponse {
    pub termination_time: TerminationTime,
    pub current_time: CurrentTime,
}

impl XmlDeserialize for RenewResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let termination_time = root
            .child_parse("TerminationTime")?
            .ok_or_else(|| "RenewResponse missing TerminationTime".to_owned())?;
        let current_time = root.child_parse_or_default("CurrentTime")?;
        Ok(Self {
            termination_time,
            current_time,
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Unsubscribe {}

impl XmlSerialize for Unsubscribe {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.empty("wsnt:Unsubscribe", &[("xmlns:wsnt", WSNT_NS)])?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct UnsubscribeResponse {}

impl XmlDeserialize for UnsubscribeResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let _ = parse_root(xml)?;
        Ok(Self {})
    }
}
