//! Color Filter Array (CFA) Demosaicing.
//!
//! This transform module acts as a high-level wrapper around the demosaicing algorithms
//! defined in [`crate::processing::demosaic`]. It handles the selection of the appropriate
//! algorithm and manages the conversion from raw sensor data to RGB image buffers.

use crate::core::RgbImage;
use crate::core::image::RawImage;
use crate::error::RawResult;
use crate::processing::demosaic::DemosaicMethod;

/// Demosaicing transform pipeline step.
pub struct CfaTransform {
    method: DemosaicMethod,
}

impl CfaTransform {
    /// Create a new CFA transform with the specified demosaicing method.
    pub fn new(method: DemosaicMethod) -> Self {
        Self { method }
    }

    /// Apply demosaicing to a RawImage, producing an RgbImage.
    ///
    /// # Errors
    /// Returns [`ProcessingError::Demosaic`](crate::error::ProcessingError::Demosaic)
    /// if the method cannot demosaic `raw`.
    pub fn apply(&self, raw: &RawImage) -> RawResult<RgbImage> {
        Ok(self.method.to_demosaic().demosaic(raw)?)
    }
}

impl Default for CfaTransform {
    fn default() -> Self {
        Self::new(DemosaicMethod::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::image::{CfaPattern, Dimensions, Rect, XTransPattern};
    use crate::error::{ProcessingError, RawError};
    use crate::processing::demosaic::{BayerAlgorithm, XTransAlgorithm};

    /// A 12x12 image with `area` as its active area.
    fn raw(area: Rect, xtrans: bool) -> RawImage {
        let size = Dimensions::new(12, 12).unwrap();
        let mut raw = RawImage::new(size, area, 14, CfaPattern::Rggb);
        raw.set_xtrans_pattern(xtrans.then(XTransPattern::standard));
        raw
    }

    #[track_caller]
    fn assert_refused(method: DemosaicMethod, raw: &RawImage) {
        let result = CfaTransform::new(method).apply(raw);
        assert!(
            matches!(
                result,
                Err(RawError::Processing(ProcessingError::Demosaic(_)))
            ),
            "{method}: {result:?}"
        );
    }

    #[test]
    fn a_demosaic_failure_is_a_processing_error() {
        let full = Rect::from_coords(0, 0, 12, 12).unwrap();
        let small = Rect::from_coords(0, 0, 5, 5).unwrap();
        let xtrans = DemosaicMethod::XTrans(XTransAlgorithm::Fast);

        assert!(CfaTransform::new(xtrans).apply(&raw(full, true)).is_ok());
        assert_refused(xtrans, &raw(full, false));
        assert_refused(xtrans, &raw(small, true));
        assert_refused(DemosaicMethod::Auto, &raw(small, true));
        assert_refused(DemosaicMethod::Auto, &raw(small, false));
    }

    #[test]
    fn an_active_area_or_data_that_does_not_fit_is_refused() {
        let methods = [
            DemosaicMethod::Auto,
            DemosaicMethod::Bayer(BayerAlgorithm::Bilinear),
            DemosaicMethod::None,
        ];
        for method in methods {
            for (x, y, width, height) in [
                (1, 0, 12, 12),
                (0, 1, 12, 12),
                (u32::MAX, 0, 12, 12),
                (0, 0, u32::MAX, u32::MAX),
            ] {
                let area = Rect::from_coords(x, y, width, height).unwrap();
                assert_refused(method, &raw(area, false));
            }

            let mut short = raw(Rect::from_coords(0, 0, 12, 12).unwrap(), false);
            assert!(CfaTransform::new(method).apply(&short).is_ok());
            short.data.pop();
            assert_refused(method, &short);
        }
    }
}
