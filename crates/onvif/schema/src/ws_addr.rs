//! WS-Addressing endpoint reference types (`http://www.w3.org/2005/08/addressing`).

use crate::xml::Node;

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct ReferenceParametersType {}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct MetadataType {}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct EndpointReferenceType {
    pub address: String,
    pub reference_parameters: Option<ReferenceParametersType>,
    pub metadata: Option<MetadataType>,
}

impl EndpointReferenceType {
    pub(crate) fn from_node(node: &Node) -> Self {
        Self {
            address: node.child_string("Address"),
            reference_parameters: node
                .child("ReferenceParameters")
                .filter(|rp| !rp.children.is_empty() || !rp.text.trim().is_empty())
                .map(|_| ReferenceParametersType {}),
            metadata: node.child("Metadata").map(|_| MetadataType {}),
        }
    }
}
