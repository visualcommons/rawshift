//! Peak signal-to-noise ratio.

/// The PSNR of `candidate` against `reference` in dB: `10 * log10(peak^2 / MSE)`.
///
/// `peak` is the largest signal that the samples can hold. For sensor samples that is the
/// white level minus the black level, not the largest number of the bit depth. Equal
/// samples give infinity.
///
/// Returns `None` if the lengths differ, there are no samples, or `peak` is 0.
pub fn psnr(reference: &[u16], candidate: &[u16], peak: u16) -> Option<f64> {
    if reference.len() != candidate.len() || reference.is_empty() || peak == 0 {
        return None;
    }
    // Exact: a `u64` holds 2^32 squared differences of 16-bit samples.
    let squared_error: u64 = reference
        .iter()
        .zip(candidate)
        .map(|(&a, &b)| u64::from(a.abs_diff(b)).pow(2))
        .sum();
    let mse = squared_error as f64 / reference.len() as f64;
    Some(10.0 * (f64::from(peak).powi(2) / mse).log10())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn assert_db(actual: Option<f64>, expected: f64) {
        let actual = actual.unwrap();
        assert!((actual - expected).abs() < 1e-9, "{actual} dB");
    }

    #[test]
    fn known_answers() {
        // An error of 1 everywhere: 20 * log10(peak).
        assert_db(psnr(&[10, 20, 30], &[11, 19, 31], 1000), 60.0);
        // One error of 2 in four samples also has a mean square of 1.
        assert_db(psnr(&[5, 5, 5, 5], &[5, 7, 5, 5], 1000), 60.0);
        // 20 * log10(255), the figure usually given for 8 bits.
        assert_db(psnr(&[0], &[1], 255), 48.130_803_608_679_1);
        // An error as large as the peak.
        assert_db(psnr(&[0, u16::MAX], &[u16::MAX, 0], u16::MAX), 0.0);
    }

    #[test]
    fn equal_samples_are_infinite() {
        assert_eq!(psnr(&[1, 2, 3], &[1, 2, 3], 4095), Some(f64::INFINITY));
    }

    #[test]
    fn refuses_what_has_no_answer() {
        assert_eq!(psnr(&[1, 2], &[1], 4095), None);
        assert_eq!(psnr(&[], &[], 4095), None);
        assert_eq!(psnr(&[1], &[2], 0), None);
    }
}
