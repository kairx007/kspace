# kspace

kspace shows developers where the disk space on their Mac went and lets them reclaim it safely. This glossary fixes the words used for what it finds and what it does.

## Language

### Finding

**Scan**:
A complete walk of a chosen folder and everything inside it.
_Avoid_: Search, analysis, index

**Cache Check**:
A look at known developer cache locations across the Mac, without walking every folder.
_Avoid_: Dev scan, quick scan

**Detector**:
The knowledge of how to recognise one **Category** of **Reclaimable** items.
_Avoid_: Rule, matcher, plugin

**Category**:
A kind of **Reclaimable** item, such as JavaScript dependencies or Docker build cache.
_Avoid_: Type, group, tag

**Reclaimable**:
Describes an item that a **Detector** recognised and that is **Safe** or **Careful**. An ordinary folder is never Reclaimable, whatever its size.
_Avoid_: Junk, garbage, cleanable

**Project**:
The nearest folder whose **Evidence** identifies a **Reclaimable** item, so each package in a monorepo is its own Project. Shared caches belong to no Project.
_Avoid_: Repo, workspace, codebase

### Levels

**Safe**:
The level of an item that can be rebuilt or downloaded again, backed by **Evidence** as well as a matching name.
_Avoid_: Disposable, clean

**Careful**:
The level of any item that is neither **Safe** nor **Protected**, including ordinary folders and items holding files tracked by git.
_Avoid_: Risky, warning, unknown

**Protected**:
The level of an item that kspace never deletes, whatever access it has been given.
_Avoid_: Locked, system, read-only

**Evidence**:
Something found near an item that confirms what the item is, such as a `package.json` beside `node_modules`.
_Avoid_: Proof, marker, hint

### Deleting

**Unsaved Work**:
Anything in a git repo that deleting it would lose for good: uncommitted or untracked files, unpushed commits, stashes, and ignored files outside **Reclaimable** items. A repo with no remote is all Unsaved Work.
_Avoid_: Dirty, uncommitted changes

**In Use**:
Describes an item that a running program appears to be using. It is a warning and doesn't change the item's level.
_Avoid_: Locked, active, busy

**History**:
The lasting record of every item kspace was asked to delete, and what came of it.
_Avoid_: Log, journal, report

### Space

**Size**:
The disk space an item occupies, which is an estimate of what deleting it would free.
_Avoid_: Apparent size, file size

**Freed**:
The measured increase in free disk space after a deletion.
_Avoid_: Saved, cleaned, recovered

**In Trash**:
Space held by items moved to the Trash, which is not **Freed** until the Trash is emptied.
_Avoid_: Pending, deleted

**Unaccounted Space**:
The difference between the space macOS reports as used and the space a **Scan** of the whole Mac found.
_Avoid_: Hidden space, missing space, system data
