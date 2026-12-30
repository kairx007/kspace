//! The detectors a scan uses, one module for each ecosystem. The
//! caches that all projects share can have a module of their own.
//!
//! To add one, write it in the module of its ecosystem and list it in [`all`].

mod app_caches;
mod contents;
mod homebrew;
mod javascript;
mod javascript_caches;
mod jvm;
mod python;
mod python_caches;
mod rust;
mod xcode;

use std::path::Path;

use crate::detector::{Candidate, Detection, Detector};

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
        Box::new(rust::Downloads),
        Box::new(javascript_caches::NpmCache),
        Box::new(javascript_caches::PnpmStore),
        Box::new(javascript_caches::PnpmMetadata),
        Box::new(javascript_caches::YarnCache),
        Box::new(javascript_caches::YarnArchives),
        Box::new(javascript_caches::BunCache),
        Box::new(python_caches::PipCache),
        Box::new(python_caches::UvCache),
        // The last one, for whatever no other knows.
        Box::new(app_caches::AppCache),
    ]
}

/// Whether what is at `path` is installed software, which is never listed
/// whatever a detector says.
fn is_installed(path: &Path) -> bool {
    homebrew::is_installed(path)
}

/// What the first of these detectors to recognise a candidate says about it.
pub(crate) fn detect(detectors: &[Box<dyn Detector>], candidate: &Candidate) -> Option<Detection> {
    detectors
        .iter()
        .find_map(|detector| detector.detect(candidate))
        // Unlike other software, Homebrew's isn't even listed as careful.
        .filter(|_| !is_installed(candidate.path()))
}
