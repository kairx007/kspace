//! Finding out which running programs use an item, as well as that can be told
//! without administrator access: the programs of other users stay unseen.

use std::collections::{BTreeSet, HashSet};
use std::process::{self, Command};

use super::Warning;
use crate::programs::Programs;
use crate::tree::Tree;

const LSOF: &str = "/usr/sbin/lsof";

/// The files that all programs have open, or as many as could be found out.
#[derive(Debug)]
pub(super) struct OpenFiles {
    files: Vec<OpenFile>,
    /// The inodes of files on a disk that `lsof` didn't tell.
    half_known: HashSet<u64>,
    /// Whether there may be more.
    partly: bool,
}

#[derive(Debug)]
struct OpenFile {
    program: String,
    device: i32,
    inode: u64,
}

impl OpenFiles {
    /// Asks for all files at once, as asking about a folder makes `lsof` walk
    /// it. They are told apart by identity, so no path can mislead this.
    pub(super) fn read(programs: &dyn Programs) -> Self {
        let mut command = Command::new(LSOF);
        // Numbers for hosts and ports, no warnings, whole names of programs.
        command.args(["-nPw", "+c0", "-F", "pcfDi"]);
        match programs.finish(command) {
            Ok(ended) => {
                let mut open = Self::parse(&String::from_utf8_lossy(&ended.printed));
                open.partly |= ended.code != Some(0);
                open
            }
            Err(_) => Self {
                files: Vec::new(),
                half_known: HashSet::new(),
                partly: true,
            },
        }
    }

    /// Each line is a letter for what it tells, and that. Those about a
    /// program come before those about its files.
    fn parse(printed: &str) -> Self {
        let mut files = Vec::new();
        let mut half_known = HashSet::new();
        let mut any_program = false;
        let mut partly = false;
        let mut own = false;
        let mut program = String::new();
        let mut device = None;
        for line in printed.lines() {
            let Some((kind, value)) = line.split_at_checked(1) else {
                partly = true;
                continue;
            };
            match kind {
                "p" => {
                    any_program = true;
                    own = value.parse() == Ok(process::id());
                    program.clear();
                    device = None;
                }
                "c" => program = value.into(),
                "f" => device = None,
                "D" => {
                    let number = value.strip_prefix("0x").unwrap_or(value);
                    let number = u32::from_str_radix(number, 16).ok();
                    partly |= number.is_none();
                    device = number.map(u32::cast_signed);
                }
                "i" => match (value.parse(), device) {
                    (Ok(inode), Some(device)) if !own => files.push(OpenFile {
                        program: program.clone(),
                        device,
                        inode,
                    }),
                    (Ok(inode), None) if !own => {
                        half_known.insert(inode);
                    }
                    (Ok(_), _) => {}
                    (Err(_), _) => partly = true,
                },
                _ => partly = true,
            }
        }
        Self {
            files,
            half_known,
            partly: partly || !any_program,
        }
    }

    /// What to say about the item that a tree is of.
    pub(super) fn warnings(&self, tree: &Tree) -> Vec<Warning> {
        let identities = tree.ids().filter_map(|id| tree.identity(id));
        let inside: HashSet<_> = identities.map(|i| (i.device, i.inode)).collect();
        let used = self.files.iter();
        let used = used.filter(|file| inside.contains(&(file.device, file.inode)));
        let programs: BTreeSet<_> = used.map(|file| file.program.clone()).collect();
        let mut warnings = Vec::new();
        if !programs.is_empty() {
            let programs = programs.into_iter().collect();
            warnings.push(Warning::InUse { programs });
        }
        let half_known = inside
            .iter()
            .any(|(_, inode)| self.half_known.contains(inode));
        if self.partly || half_known {
            warnings.push(Warning::UseUnknown);
        }
        warnings
    }
}
