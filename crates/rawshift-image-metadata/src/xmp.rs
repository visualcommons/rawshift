//! XMP packet validation for image export.
//!
//! Every format embeds XMP through its gamut encoder, and some of those carry
//! the packet verbatim. Checking it first keeps a malformed one out of the
//! output.

/// The XMP payload is not a well-formed XMP packet.
#[derive(Debug)]
pub struct InvalidXmp(String);

impl std::fmt::Display for InvalidXmp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid XMP packet: {}", self.0)
    }
}

impl std::error::Error for InvalidXmp {}

/// Check that `packet` parses as an XMP packet with `gamut-xmp`.
///
/// # Errors
/// [`InvalidXmp`], with the parser's message, when it does not.
pub fn validate(packet: &[u8]) -> Result<(), InvalidXmp> {
    gamut_xmp::XmpMeta::parse(packet)
        .map(|_| ())
        .map_err(|e| InvalidXmp(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_a_packet_and_rejects_malformed_ones() {
        let packet = b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
            <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"/>\
            </x:xmpmeta>";
        assert!(validate(packet).is_ok());
        // Not XML at all, and XML without the required `rdf:RDF` element.
        assert!(validate(b"not xmp").is_err());
        assert!(validate(b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"/>").is_err());
    }
}
