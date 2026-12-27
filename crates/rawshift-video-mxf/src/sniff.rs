//! Signature detection for MXF.

use rawshift_video_core::{ContainerId, ContainerSniffer, sniff};

/// Marker for MXF detection and demuxing.
pub struct Mxf;

impl ContainerSniffer for Mxf {
    const CONTAINER: ContainerId = ContainerId::Mxf;

    fn matches(data: &[u8]) -> bool {
        sniff::detect(data) == Some(ContainerId::Mxf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_partition_pack_matches() {
        let key = *b"\x06\x0e\x2b\x34\x02\x05\x01\x01\x0d\x01\x02\x01\x01\x02\x04\x00";
        assert!(Mxf::matches(&key));
        assert!(!Mxf::matches(&key[..10]));
        assert!(!Mxf::matches(b"RIFF\0\0\0\0AVI LIST"));
    }
}
