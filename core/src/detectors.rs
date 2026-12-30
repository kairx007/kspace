//! The detectors a scan uses, one module for each ecosystem.
//!
//! To add one, write it in the module of its ecosystem and list it in [`all`].

mod javascript;
mod rust;

use crate::detector::Detector;

/// Every detector. The first to recognise something decides what it is.
pub(crate) fn all() -> Vec<Box<dyn Detector>> {
    vec![
        Box::new(javascript::Dependencies),
        Box::new(javascript::NextOutput),
        Box::new(rust::BuildOutput),
    ]
}
