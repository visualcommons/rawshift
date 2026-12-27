use crate::core::RgbImage;
use crate::core::image::RawImage;
use crate::error::{ProcessingError, RawError};

/// Error type for demosaicing operations.
#[derive(Debug, Clone)]
pub enum DemosaicError {
    /// Output buffer size does not match expected size
    BufferSizeMismatch {
        /// Expected buffer size in u16 elements
        expected: usize,
        /// Actual buffer size provided
        actual: usize,
    },
    /// Invalid image dimensions
    InvalidDimensions,
    /// The requested demosaicing algorithm is not yet implemented
    UnsupportedAlgorithm(&'static str),
    /// An X-Trans algorithm was given an image without an X-Trans pattern
    MissingXTransPattern,
}

impl std::fmt::Display for DemosaicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DemosaicError::BufferSizeMismatch { expected, actual } => {
                write!(
                    f,
                    "buffer size mismatch: expected {} elements, got {}",
                    expected, actual
                )
            }
            DemosaicError::InvalidDimensions => write!(f, "invalid image dimensions"),
            DemosaicError::UnsupportedAlgorithm(name) => {
                write!(f, "demosaicing algorithm '{}' is not yet implemented", name)
            }
            DemosaicError::MissingXTransPattern => {
                write!(f, "the image has no X-Trans pattern")
            }
        }
    }
}

impl std::error::Error for DemosaicError {}

impl From<DemosaicError> for RawError {
    fn from(error: DemosaicError) -> Self {
        ProcessingError::Demosaic(error.to_string()).into()
    }
}

// =============================================================================
// High-Level API: DemosaicMethod enum
// =============================================================================

/// High-level selection of demosaicing based on sensor architecture.
///
/// This enum provides a user-friendly API for selecting demosaicing algorithms.
/// Use [`to_demosaic()`](Self::to_demosaic) to get a trait object that implements
/// the actual algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DemosaicMethod {
    /// The default X-Trans algorithm for an image with an X-Trans pattern, and the
    /// default Bayer algorithm for any other.
    #[default]
    Auto,

    /// Algorithms strictly for 2x2 Bayer patterns (Sony, Canon, Nikon, DNG, etc.)
    Bayer(BayerAlgorithm),

    /// Algorithms strictly for 6x6 Fujifilm X-Trans patterns.
    XTrans(XTransAlgorithm),

    /// Returns the raw monochrome CFA data without color reconstruction.
    None,
}

impl std::fmt::Display for DemosaicMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DemosaicMethod::Auto => write!(f, "Auto"),
            DemosaicMethod::Bayer(algo) => write!(f, "Bayer({})", algo),
            DemosaicMethod::XTrans(algo) => write!(f, "XTrans({})", algo),
            DemosaicMethod::None => write!(f, "None"),
        }
    }
}

impl DemosaicMethod {
    /// Get the demosaicing algorithm implementation.
    ///
    /// For `Auto`, this returns [`AutoDemosaic`], which chooses per image.
    /// For `None`, this returns a no-op passthrough.
    pub fn to_demosaic(&self) -> Box<dyn Demosaic + Send + Sync> {
        match self {
            DemosaicMethod::Auto => Box::new(AutoDemosaic),
            DemosaicMethod::Bayer(algo) => algo.to_demosaic(),
            DemosaicMethod::XTrans(algo) => algo.to_demosaic(),
            DemosaicMethod::None => Box::new(NoDemosaic),
        }
    }
}

/// Valid algorithms for standard Bayer sensors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum BayerAlgorithm {
    /// Industry standard for high-detail, low-noise images.
    #[default]
    Amaze,
    /// High-ISO specialist; treats noise as a statistical probability.
    Lmmse,
    /// Fast, high-quality alternative to AMaZE; great for organic shapes.
    Rcd,
    /// Very fast; low-quality. Suitable for previews.
    Bilinear,
}

impl std::fmt::Display for BayerAlgorithm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BayerAlgorithm::Amaze => write!(f, "AMaZE"),
            BayerAlgorithm::Lmmse => write!(f, "LMMSE"),
            BayerAlgorithm::Rcd => write!(f, "RCD"),
            BayerAlgorithm::Bilinear => write!(f, "Bilinear"),
        }
    }
}

impl BayerAlgorithm {
    /// Get the demosaicing algorithm implementation.
    pub fn to_demosaic(&self) -> Box<dyn Demosaic + Send + Sync> {
        match self {
            BayerAlgorithm::Amaze => Box::new(bayer::Amaze),
            BayerAlgorithm::Lmmse => Box::new(bayer::Lmmse),
            BayerAlgorithm::Rcd => Box::new(bayer::Rcd),
            BayerAlgorithm::Bilinear => Box::new(Bilinear),
        }
    }
}

/// Valid algorithms for Fujifilm X-Trans sensors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum XTransAlgorithm {
    /// The standard for X-Trans; handles the complex 6x6 grid.
    #[default]
    Markesteijn,
    /// Slower 3-pass version that aggressively reduces moiré/false colors.
    Markesteijn3Pass,
    /// Faster, simpler interpolation for X-Trans previews.
    Fast,
}

impl std::fmt::Display for XTransAlgorithm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            XTransAlgorithm::Markesteijn => write!(f, "Markesteijn"),
            XTransAlgorithm::Markesteijn3Pass => write!(f, "Markesteijn 3-Pass"),
            XTransAlgorithm::Fast => write!(f, "Fast"),
        }
    }
}

impl XTransAlgorithm {
    /// Get the demosaicing algorithm implementation.
    pub fn to_demosaic(&self) -> Box<dyn Demosaic + Send + Sync> {
        match self {
            XTransAlgorithm::Markesteijn => Box::new(xtrans::Markesteijn),
            XTransAlgorithm::Markesteijn3Pass => Box::new(xtrans::Markesteijn3Pass),
            XTransAlgorithm::Fast => Box::new(xtrans::XTransFast),
        }
    }
}

// =============================================================================
// Demosaic Trait (Low-Level Implementation Interface)
// =============================================================================

/// Trait for demosaicing algorithms.
///
/// Implementors should override [`demosaic_into`](Self::demosaic_into) as the primary method.
/// The [`demosaic`](Self::demosaic) method provides a convenience wrapper that allocates output.
///
/// # Example
///
/// ```ignore
/// use rawshift::processing::demosaic::{Bilinear, Demosaic};
///
/// let demosaiced = Bilinear.demosaic(&raw_image)?;
/// ```
pub trait Demosaic {
    /// Demosaic a raw image into a pre-allocated RGB buffer.
    ///
    /// This is the primary method that implementors must override.
    /// The output buffer must have exactly `width * height * 3` elements.
    ///
    /// # Arguments
    /// * `raw` - The raw image to demosaic
    /// * `output` - Pre-allocated buffer for RGB output (interleaved R, G, B, R, G, B, ...)
    ///
    /// # Errors
    /// Returns [`DemosaicError::BufferSizeMismatch`] if buffer size is incorrect.
    fn demosaic_into(&self, raw: &RawImage, output: &mut [u16]) -> Result<(), DemosaicError>;

    /// Demosaic a raw image into a newly allocated RGB image.
    ///
    /// This is a convenience wrapper that allocates the output buffer
    /// and calls [`demosaic_into`](Self::demosaic_into).
    ///
    /// # Errors
    /// Returns [`DemosaicError::InvalidDimensions`], before it allocates, if the
    /// active area reaches past the sensor or the data does not cover the sensor.
    /// Otherwise returns the error of [`demosaic_into`](Self::demosaic_into).
    fn demosaic(&self, raw: &RawImage) -> Result<RgbImage, DemosaicError> {
        let area = raw.active_area();
        let (width, height) = (area.size.width(), area.size.height());
        let fits = |origin: u32, length: u32, sensor: u32| {
            origin.checked_add(length).is_some_and(|end| end <= sensor)
        };
        let samples = u64::from(raw.width()) * u64::from(raw.height());
        if !fits(area.origin.x, width, raw.width())
            || !fits(area.origin.y, height, raw.height())
            || (raw.data.len() as u64) < samples
        {
            return Err(DemosaicError::InvalidDimensions);
        }

        let mut data = vec![0u16; (width as usize) * (height as usize) * 3];
        self.demosaic_into(raw, &mut data)?;
        RgbImage::new(width, height, data).map_err(|_| DemosaicError::InvalidDimensions)
    }
}

// =============================================================================
// Submodules
// =============================================================================

mod bilinear;
pub use bilinear::Bilinear;

pub mod bayer;
pub mod xtrans;

// =============================================================================
// Automatic selection (for DemosaicMethod::Auto)
// =============================================================================

/// Demosaics each image with the default algorithm for its sensor.
///
/// This is used when `DemosaicMethod::Auto` is selected. An image with an
/// X-Trans pattern gets [`XTransAlgorithm::default`], and any other gets
/// [`BayerAlgorithm::default`].
pub struct AutoDemosaic;

impl Demosaic for AutoDemosaic {
    fn demosaic_into(&self, raw: &RawImage, output: &mut [u16]) -> Result<(), DemosaicError> {
        let demosaic = if raw.xtrans_pattern().is_some() {
            XTransAlgorithm::default().to_demosaic()
        } else {
            BayerAlgorithm::default().to_demosaic()
        };
        demosaic.demosaic_into(raw, output)
    }
}

// =============================================================================
// No-op Demosaic (for DemosaicMethod::None)
// =============================================================================

/// No-op demosaicing that copies raw values to the first channel.
///
/// This is used when `DemosaicMethod::None` is selected. It produces
/// a grayscale image from the raw CFA data without any interpolation.
pub struct NoDemosaic;

impl Demosaic for NoDemosaic {
    fn demosaic_into(&self, raw: &RawImage, output: &mut [u16]) -> Result<(), DemosaicError> {
        let width = raw.active_area().size.width() as usize;
        let height = raw.active_area().size.height() as usize;
        let x_offset = raw.active_area().origin.x as usize;
        let y_offset = raw.active_area().origin.y as usize;
        let raw_width = raw.width() as usize;

        let expected_size = width * height * 3;
        if output.len() != expected_size {
            return Err(DemosaicError::BufferSizeMismatch {
                expected: expected_size,
                actual: output.len(),
            });
        }

        // Copy raw values to all three channels (grayscale output)
        for y in 0..height {
            for x in 0..width {
                let raw_idx = (y + y_offset) * raw_width + (x + x_offset);
                let out_idx = (y * width + x) * 3;
                let value = raw.data[raw_idx];
                output[out_idx] = value;
                output[out_idx + 1] = value;
                output[out_idx + 2] = value;
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_demosaic_error_display() {
        let err = DemosaicError::BufferSizeMismatch {
            expected: 300,
            actual: 100,
        };
        let msg = format!("{}", err);
        assert!(msg.contains("300"));
        assert!(msg.contains("100"));

        let err = DemosaicError::InvalidDimensions;
        let msg = format!("{}", err);
        assert!(msg.contains("dimension"));
    }

    #[test]
    fn test_demosaic_method_default() {
        let method = DemosaicMethod::default();
        assert_eq!(method, DemosaicMethod::Auto);
    }

    #[test]
    fn test_bayer_algorithm_default() {
        let algo = BayerAlgorithm::default();
        assert_eq!(algo, BayerAlgorithm::Amaze);
    }

    #[test]
    fn test_xtrans_algorithm_default() {
        let algo = XTransAlgorithm::default();
        assert_eq!(algo, XTransAlgorithm::Markesteijn);
    }

    #[test]
    fn auto_picks_the_algorithm_from_the_sensor_pattern() {
        use crate::core::image::{CfaPattern, Dimensions, Point, Rect, XTransPattern};

        let size = Dimensions::new(12, 12).unwrap();
        let area = Rect::new(Point::ORIGIN, size);
        let mut raw = RawImage::builder(size, area, 14, CfaPattern::Rggb)
            .data((0..144u16).map(|i| i * 37 % 101 * 100).collect())
            .build();
        let output = |method: DemosaicMethod, raw: &RawImage| {
            let rgb = method.to_demosaic().demosaic(raw).unwrap();
            rgb.data().to_vec()
        };
        let bayer = DemosaicMethod::Bayer(BayerAlgorithm::Amaze);
        let xtrans = DemosaicMethod::XTrans(XTransAlgorithm::Markesteijn);

        let auto = output(DemosaicMethod::Auto, &raw);
        assert_eq!(auto, output(bayer, &raw));

        raw.set_xtrans_pattern(Some(XTransPattern::standard()));
        let auto = output(DemosaicMethod::Auto, &raw);
        assert_eq!(auto, output(xtrans, &raw));
        assert_ne!(auto, output(bayer, &raw));
    }

    /// A scene of one colour inside a masked border develops to that colour, up to each
    /// edge of the active area and wherever the area starts in the colour pattern.
    #[test]
    fn the_active_area_keeps_its_colours_and_leaves_out_the_border() {
        use crate::core::image::{CfaPattern, Dimensions, Rect, XTransPattern};

        const COLOUR: [u16; 3] = [9000, 5000, 3000];
        let check = |method, pattern: CfaPattern, xtrans: Option<XTransPattern>, x, y| {
            let area = Rect::from_coords(x, y, 13, 12).unwrap();
            let size = Dimensions::new(24, 23).unwrap();
            let mut raw = RawImage::builder(size, area, 14, pattern)
                .data(vec![0; 24 * 23])
                .build();
            raw.set_xtrans_pattern(xtrans);
            for row in y..area.bottom() {
                for column in x..area.right() {
                    let channel = match &xtrans {
                        Some(xtrans) => xtrans.color_at(column as usize, row as usize),
                        None => pattern.to_array()[(row % 2 * 2 + column % 2) as usize],
                    };
                    raw.data[(row * 24 + column) as usize] = COLOUR[usize::from(channel)];
                }
            }
            let rgb = DemosaicMethod::to_demosaic(&method).demosaic(&raw).unwrap();
            assert_eq!((rgb.width(), rgb.height()), (13, 12));
            for (i, pixel) in rgb.data().as_chunks::<3>().0.iter().enumerate() {
                assert!(
                    pixel.iter().zip(COLOUR).all(|(&a, b)| a.abs_diff(b) <= 1),
                    "{method} {pattern:?} at {x},{y}: pixel {i} is {pixel:?}"
                );
            }
        };

        for algorithm in [
            BayerAlgorithm::Amaze,
            BayerAlgorithm::Lmmse,
            BayerAlgorithm::Rcd,
            BayerAlgorithm::Bilinear,
        ] {
            for pattern in [
                CfaPattern::Rggb,
                CfaPattern::Grbg,
                CfaPattern::Gbrg,
                CfaPattern::Bggr,
            ] {
                for (x, y) in [(4, 4), (5, 4), (4, 5), (5, 5)] {
                    check(DemosaicMethod::Bayer(algorithm), pattern, None, x, y);
                }
            }
        }
        for algorithm in [
            XTransAlgorithm::Markesteijn,
            XTransAlgorithm::Markesteijn3Pass,
            XTransAlgorithm::Fast,
        ] {
            for (x, y) in (0..36).map(|i| (4 + i % 6, 4 + i / 6)) {
                let xtrans = Some(XTransPattern::standard());
                check(
                    DemosaicMethod::XTrans(algorithm),
                    CfaPattern::Rggb,
                    xtrans,
                    x,
                    y,
                );
            }
        }
    }

    #[test]
    fn test_demosaic_method_variants() {
        // Just ensure all variants can be created
        let _ = DemosaicMethod::Auto;
        let _ = DemosaicMethod::Bayer(BayerAlgorithm::Bilinear);
        let _ = DemosaicMethod::XTrans(XTransAlgorithm::Fast);
        let _ = DemosaicMethod::None;
    }
}
