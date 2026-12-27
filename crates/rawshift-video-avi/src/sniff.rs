//! Signature detection for AVI.

use rawshift_video_core::{ContainerId, ContainerSniffer, sniff};

/// Marker for AVI detection and demuxing.
pub struct Avi;

impl ContainerSniffer for Avi {
    const CONTAINER: ContainerId = ContainerId::Avi;

    fn matches(data: &[u8]) -> bool {
        sniff::detect(data) == Some(ContainerId::Avi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_avi_matches() {
        assert!(Avi::matches(b"RIFF\0\0\0\0AVI LIST"));
        assert!(!Avi::matches(b"RIFF\0\0\0\0WAVEfmt "));
        assert!(!Avi::matches(b"RIFF\0\0\0\0AVI"));
    }
}
