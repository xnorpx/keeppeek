//! WS-Discovery probe and probe-match envelopes.

pub mod probe {
    use crate::{transport::XmlSerialize, xml::XmlWriter};

    #[derive(Default, Clone, Eq, PartialEq, Debug)]
    pub struct Probe {
        pub types: String,
    }

    #[derive(Default, Clone, Eq, PartialEq, Debug)]
    pub struct Header {
        pub message_id: String,
        pub to: String,
        pub action: String,
    }

    #[derive(Default, Clone, Eq, PartialEq, Debug)]
    pub struct Body {
        pub probe: Probe,
    }

    #[derive(Default, Clone, Eq, PartialEq, Debug)]
    pub struct Envelope {
        pub header: Header,
        pub body: Body,
    }

    impl XmlSerialize for Envelope {
        fn to_xml(&self) -> Result<String, String> {
            let mut w = XmlWriter::with_declaration()?;
            w.start(
                "s:Envelope",
                &[
                    ("xmlns:d", "http://schemas.xmlsoap.org/ws/2005/04/discovery"),
                    ("xmlns:dn", "http://www.onvif.org/ver10/network/wsdl"),
                    ("xmlns:s", "http://www.w3.org/2003/05/soap-envelope"),
                    (
                        "xmlns:w",
                        "http://schemas.xmlsoap.org/ws/2004/08/addressing",
                    ),
                ],
            )?;
            w.start("s:Header", &[])?;
            w.text_elem("w:MessageID", &self.header.message_id)?;
            w.text_elem("w:To", &self.header.to)?;
            w.text_elem("w:Action", &self.header.action)?;
            w.end("s:Header")?;
            w.start("s:Body", &[])?;
            w.start("d:Probe", &[])?;
            w.text_elem("d:Types", &self.body.probe.types)?;
            w.end("d:Probe")?;
            w.end("s:Body")?;
            w.end("s:Envelope")?;
            w.finish()
        }
    }
}

pub mod endpoint_reference {
    #[derive(Default, Clone, Eq, PartialEq, Debug)]
    pub struct EndpointReference {
        pub address: String,
    }
}

pub mod probe_matches {
    use super::endpoint_reference::EndpointReference;
    use crate::{
        transport::XmlDeserialize,
        xml::{Node, parse_root},
    };
    use percent_encoding::percent_decode_str;
    use url::Url;

    #[derive(Default, Clone, Eq, PartialEq, Debug)]
    pub struct ProbeMatch {
        pub endpoint_reference: Option<EndpointReference>,
        pub types: Option<String>,
        pub scopes: Option<String>,
        pub x_addrs: Option<String>,
    }

    #[derive(Default, Clone, Eq, PartialEq, Debug)]
    pub struct ProbeMatches {
        pub probe_match: Vec<ProbeMatch>,
    }

    #[derive(Default, Clone, Eq, PartialEq, Debug)]
    pub struct Header {
        pub relates_to: String,
    }

    #[derive(Default, Clone, Eq, PartialEq, Debug)]
    pub struct Body {
        pub probe_matches: ProbeMatches,
    }

    #[derive(Default, Clone, Eq, PartialEq, Debug)]
    pub struct Envelope {
        pub header: Header,
        pub body: Body,
    }

    impl ProbeMatch {
        pub(crate) fn from_node(node: &Node) -> Self {
            Self {
                endpoint_reference: node.child("EndpointReference").map(|ep| EndpointReference {
                    address: ep.child_string("Address"),
                }),
                types: node.opt_child_string("Types"),
                scopes: node.opt_child_string("Scopes"),
                x_addrs: node.opt_child_string("XAddrs"),
            }
        }

        pub fn types(&self) -> Vec<&str> {
            self.types
                .as_deref()
                .unwrap_or("")
                .split_whitespace()
                .map(|t| t.find(':').map_or(t, |idx| t.split_at(idx + 1).1))
                .collect()
        }

        pub fn scopes(&self) -> Vec<Url> {
            Self::split_string_to_urls(self.scopes.as_deref().unwrap_or(""))
        }

        pub fn x_addrs(&self) -> Vec<Url> {
            Self::split_string_to_urls(self.x_addrs.as_deref().unwrap_or(""))
        }

        pub fn name(&self) -> Option<String> {
            self.find_in_scopes("onvif://www.onvif.org/name/")
        }

        pub fn hardware(&self) -> Option<String> {
            self.find_in_scopes("onvif://www.onvif.org/hardware/")
        }

        pub fn endpoint_reference_address(&self) -> String {
            self.endpoint_reference
                .as_ref()
                .map(|e| e.address.clone())
                .unwrap_or_default()
        }

        pub fn find_in_scopes(&self, prefix: &str) -> Option<String> {
            self.scopes().iter().find_map(|url| {
                url.as_str()
                    .strip_prefix(prefix)
                    .map(|s| percent_decode_str(s).decode_utf8_lossy().into_owned())
            })
        }

        fn split_string_to_urls(s: &str) -> Vec<Url> {
            s.split_whitespace()
                .filter_map(|addr| Url::parse(addr).ok())
                .collect()
        }
    }

    impl XmlDeserialize for ProbeMatch {
        fn from_xml(xml: &str) -> Result<Self, String> {
            let root = parse_root(xml)?;
            if root.local != "ProbeMatch" {
                return Err(format!("expected <ProbeMatch>, got <{}>", root.local));
            }
            Ok(Self::from_node(&root))
        }
    }

    impl XmlDeserialize for Envelope {
        fn from_xml(xml: &str) -> Result<Self, String> {
            let root = parse_root(xml)?;
            if root.local != "Envelope" {
                return Err(format!("expected <Envelope>, got <{}>", root.local));
            }
            let relates_to = root
                .child("Header")
                .map(|h| h.child_string("RelatesTo"))
                .unwrap_or_default();
            let probe_match = root
                .child("Body")
                .and_then(|b| b.child("ProbeMatches"))
                .map(|pm| {
                    pm.children_named("ProbeMatch")
                        .map(ProbeMatch::from_node)
                        .collect()
                })
                .unwrap_or_default();
            Ok(Self {
                header: Header { relates_to },
                body: Body {
                    probe_matches: ProbeMatches { probe_match },
                },
            })
        }
    }
}
