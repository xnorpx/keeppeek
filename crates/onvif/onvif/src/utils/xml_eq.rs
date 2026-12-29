use ::xml::reader::{Error, EventReader, XmlEvent};

pub fn assert_xml_eq(actual: &str, expected: &str) {
    let actual_events: Vec<_> = without_whitespaces(actual).collect();
    let expected_events: Vec<_> = without_whitespaces(expected).collect();
    assert_eq!(actual_events, expected_events);
}

fn without_whitespaces(expected: &str) -> impl Iterator<Item = Result<XmlEvent, Error>> + '_ {
    EventReader::new(expected.as_bytes())
        .into_iter()
        .filter(|e| !matches!(e, Ok(XmlEvent::Whitespace(_))))
}
