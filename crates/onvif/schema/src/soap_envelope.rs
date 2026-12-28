//! SOAP 1.2 fault types (`http://www.w3.org/2003/05/soap-envelope`).

use crate::{
    transport::XmlDeserialize,
    xml::{Node, parse_root},
};
use std::fmt;

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct FaultcodeEnum(pub String);

impl fmt::Display for FaultcodeEnum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Subcode {
    pub value: String,
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Faultcode {
    pub value: FaultcodeEnum,
    pub subcode: Option<Subcode>,
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Reasontext {
    pub lang: String,
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Faultreason {
    pub text: Vec<Reasontext>,
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Detail {}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Fault {
    pub code: Faultcode,
    pub reason: Faultreason,
    pub node: Option<String>,
    pub role: Option<String>,
    pub detail: Option<Detail>,
}

impl Fault {
    pub fn is_unauthorized(&self) -> bool {
        self.code
            .subcode
            .as_ref()
            .is_some_and(|subcode| subcode.value.contains("NotAuthorized"))
    }

    pub(crate) fn from_node(node: &Node) -> Self {
        let code = node.child("Code").map_or_else(Faultcode::default, |c| {
            let value = FaultcodeEnum(c.child_string("Value"));
            let subcode = c.child("Subcode").map(|sub| Subcode {
                value: sub.child_string("Value"),
            });
            Faultcode { value, subcode }
        });
        let reason = node.child("Reason").map_or_else(Faultreason::default, |r| {
            let text = r
                .children_named("Text")
                .map(|t| Reasontext {
                    lang: t.attr("lang").unwrap_or_default().to_owned(),
                })
                .collect();
            Faultreason { text }
        });
        Self {
            code,
            reason,
            node: node.opt_child_string("Node"),
            role: node.opt_child_string("Role"),
            detail: node.child("Detail").map(|_| Detail {}),
        }
    }
}

impl XmlDeserialize for Fault {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        if root.local != "Fault" {
            return Err(format!("expected SOAP Fault, got <{}>", root.local));
        }
        Ok(Self::from_node(&root))
    }
}
