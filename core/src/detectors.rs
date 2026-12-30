//! The detectors a scan uses, one module for each ecosystem.
//!
//! To add one, write it in the module of its ecosystem and list it in [`all`].

mod homebrew;
mod javascript;
mod jvm;
mod python;
mod rust;
mod xcode;

use std::path::Path;

use crate::detector::Detector;

/// Every detector. The first to recognise something decides what it is.
pub(crate) fn all() -> Vec<Box<dyn Detector>> {
    vec![
        Box::new(javascript::Dependencies),
        Box::new(javascript::NextOutput),
        Box::new(rust::BuildOutput),
        Box::new(python::Bytecode),
        Box::new(python::VirtualEnvironment),
        Box::new(jvm::GradleCaches),
        Box::new(jvm::GradleDistributions),
        Box::new(jvm::MavenRepository),
        Box::new(xcode::DerivedData),
        Box::new(xcode::Simulators),
        Box::new(homebrew::Downloads),
    ]
}

/// Whether what is at `path` is installed software, which is never listed
/// whatever a detector says.
pub(crate) fn is_installed(path: &Path) -> bool {
    homebrew::is_installed(path)
}
