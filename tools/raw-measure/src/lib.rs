//! Measurements behind `docs/RAW_COMPRESSION.md`, which defines every number.
//!
//! [`pack`], [`noise`], and [`psnr`] work on plain samples. The `measure` feature adds
//! `measure`, which reads the camera files pinned in `fixtures.json` through rawshift.

#![forbid(unsafe_code)]

#[cfg(feature = "measure")]
pub mod measure;
pub mod noise;
pub mod pack;
pub mod psnr;
