//! Tells a key pressed on purpose from one that was held down, pasted, or
//! pressed before its question was on screen.

use std::time::{Duration, Instant};

use ratatui::crossterm::event::KeyCode;

/// How long a new question is on screen without any key before an answer
/// counts.
const READ: Duration = Duration::from_millis(300);
/// The same once it has been read. Keys that are pasted or were waiting come
/// closer together than this.
const QUIET: Duration = Duration::from_millis(50);

/// Most terminals don't tell a held key from one pressed again. At the slowest
/// setting of macOS, a held key repeats every 1.8 seconds.
const REPEAT: Duration = Duration::from_secs(2);

pub(super) struct Guard {
    pause: Duration,
    shown: Shown,
    /// The last key, and when it came.
    last: (KeyCode, Instant),
}

/// How far the screen has caught up with what happened last.
enum Shown {
    No,
    /// It is drawn, but keys pressed before that may still be waiting.
    Drawn(Instant),
    /// There was a look for new results since, which comes after any keys that
    /// were waiting.
    Yes(Instant),
}

impl Guard {
    /// `key` is the one that led to the first question.
    pub(super) fn new(key: KeyCode, now: Instant) -> Self {
        Self {
            pause: READ,
            shown: Shown::No,
            last: (key, now),
        }
    }

    /// Something new is asked, which has to be read first.
    pub(super) fn ask(&mut self) {
        self.pause = READ;
        self.shown = Shown::No;
    }

    /// Something is asked that only follows from the last answer.
    pub(super) fn ask_more(&mut self) {
        self.pause = QUIET;
        self.shown = Shown::No;
    }

    /// Call this whenever the whole question has been drawn.
    pub(super) fn drawn(&mut self, now: Instant) {
        if matches!(self.shown, Shown::No) {
            self.shown = Shown::Drawn(now);
        }
    }

    /// Call this on every update.
    pub(super) fn update(&mut self) {
        if let Shown::Drawn(since) = self.shown {
            self.shown = Shown::Yes(since);
        }
    }

    /// Takes in every key, and tells whether it can answer the question.
    pub(super) fn press(&mut self, key: KeyCode, now: Instant) -> bool {
        let (last, time) = self.last;
        let held = last == key && now - time < REPEAT;
        self.last = (key, now);
        let read = matches!(self.shown, Shown::Yes(since) if now - since >= self.pause);
        if read {
            self.pause = QUIET;
        }
        self.shown = Shown::No;
        read && !held
    }
}
