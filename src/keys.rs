//! What holding the key means. Which key it is, the settings say.

use std::time::{Duration, Instant};

/// Modifier keys that are down, one bit each.
pub type Keys = u16;
pub const FN: Keys = 1;
pub const LEFT_CTRL: Keys = 2;
pub const RIGHT_CTRL: Keys = 4;
pub const LEFT_ALT: Keys = 8;
pub const RIGHT_ALT: Keys = 16;
pub const LEFT_SHIFT: Keys = 32;
pub const RIGHT_SHIFT: Keys = 64;
pub const LEFT_META: Keys = 128;
pub const RIGHT_META: Keys = 256;

/// An ordinary key, as far as it matters here.
#[derive(Clone, Copy, PartialEq)]
pub enum Key {
    Escape,
    Return,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Press,
    Release,
    Cancel,
}

/// "ctrl+option" or "right-command". Each part is held by any key in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Chord(pub Vec<Keys>);

impl Chord {
    pub fn parse(text: &str) -> Option<Self> {
        let part = |name: &str| {
            let (side, name) = match name.trim().split_once('-') {
                Some(("left", name)) => (LEFT_CTRL | LEFT_ALT | LEFT_SHIFT | LEFT_META, name),
                Some(("right", name)) => (RIGHT_CTRL | RIGHT_ALT | RIGHT_SHIFT | RIGHT_META, name),
                Some(_) => return None,
                None => (Keys::MAX, name.trim()),
            };
            let keys = match name {
                "fn" => FN,
                "ctrl" | "control" => LEFT_CTRL | RIGHT_CTRL,
                "alt" | "option" => LEFT_ALT | RIGHT_ALT,
                "shift" => LEFT_SHIFT | RIGHT_SHIFT,
                "cmd" | "command" | "win" | "windows" | "super" => LEFT_META | RIGHT_META,
                _ => return None,
            };
            Some(keys & side).filter(|keys| *keys != 0)
        };
        text.to_lowercase().split('+').map(part).collect::<Option<_>>().map(Self)
    }

    fn held(&self, down: Keys) -> bool {
        self.0.iter().all(|part| down & part != 0)
    }

    fn others(&self, down: Keys) -> bool {
        down & !self.0.iter().fold(0, |all, part| all | part) != 0
    }
}

/// "right-option" as people read it: Right Option.
pub fn pretty(keys: &str) -> String {
    let word = |word: &str| word.chars().take(1).flat_map(char::to_uppercase).chain(word.chars().skip(1)).collect::<String>();
    let key = |key: &str| key.trim().split('-').map(word).collect::<Vec<_>>().join(" ");
    keys.split('+').map(key).collect::<Vec<_>>().join("+")
}

/// Another key right after it makes an ordinary shortcut. Later you are speaking, and only letting go or Escape ends
/// that. Return never does, because a stray one would throw a long dictation away.
#[derive(Default)]
pub struct Hold {
    down: bool, // Also while other keys make it something else.
    since: Option<Instant>,
}

impl Hold {
    pub fn modifiers(&mut self, chord: &Chord, down: Keys, now: Instant) -> Option<Action> {
        let (held, others) = (chord.held(down), chord.others(down));
        let before = std::mem::replace(&mut self.down, held);
        if !held {
            return self.since.take().map(|_| Action::Release);
        }
        if others {
            return self.key(Key::Other, now);
        }
        if before {
            return None;
        }
        self.since = Some(now);
        Some(Action::Press)
    }

    pub fn key(&mut self, key: Key, now: Instant) -> Option<Action> {
        let quick = now.duration_since(self.since?) < Duration::from_millis(600);
        if key == Key::Return || !(quick || key == Key::Escape) {
            return None;
        }
        self.since = None;
        Some(Action::Cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hold_release_and_combinations() {
        let (now, chord) = (Instant::now(), Chord::parse("fn").unwrap());
        let later = now + Duration::from_secs(1);
        let mut hold = Hold::default();
        assert_eq!(hold.key(Key::Other, now), None);
        assert_eq!(hold.modifiers(&chord, FN, now), Some(Action::Press));
        assert_eq!(hold.modifiers(&chord, 0, now), Some(Action::Release));
        assert_eq!(hold.modifiers(&chord, FN, now), Some(Action::Press));
        assert_eq!(hold.key(Key::Other, now), Some(Action::Cancel));
        assert_eq!(hold.modifiers(&chord, 0, now), None);
        // With Shift down first it is a shortcut, also after Shift goes up.
        assert_eq!(hold.modifiers(&chord, FN | LEFT_SHIFT, now), None);
        assert_eq!(hold.modifiers(&chord, FN, now), None);
        assert_eq!(hold.modifiers(&chord, 0, now), None);
        assert_eq!(hold.modifiers(&chord, FN, now), Some(Action::Press));
        assert_eq!(hold.key(Key::Return, now), None);
        assert_eq!(hold.key(Key::Other, later), None);
        assert_eq!(hold.modifiers(&chord, FN | LEFT_SHIFT, later), None);
        assert_eq!(hold.modifiers(&chord, FN, later), None);
        assert_eq!(hold.key(Key::Escape, later), Some(Action::Cancel));
        assert_eq!(hold.modifiers(&chord, 0, later), None);
    }

    #[test]
    fn chords() {
        let (now, chord) = (Instant::now(), Chord::parse("Ctrl + win").unwrap());
        let mut hold = Hold::default();
        assert_eq!(hold.modifiers(&chord, LEFT_CTRL, now), None);
        assert_eq!(hold.modifiers(&chord, LEFT_CTRL | LEFT_META, now), Some(Action::Press));
        assert_eq!(hold.modifiers(&chord, LEFT_META, now), Some(Action::Release));
        assert_eq!(hold.modifiers(&chord, RIGHT_CTRL | LEFT_META | LEFT_ALT, now), None);
        assert_eq!(Chord::parse("right-command").unwrap().0, [RIGHT_META]);
        for wrong in ["", "right-fn", "capslock", "ctrl+", "middle-ctrl"] {
            assert_eq!(Chord::parse(wrong), None, "{wrong}");
        }
        assert_eq!((pretty("ctrl+win"), pretty("right-option")), ("Ctrl+Win".into(), "Right Option".into()));
        for name in crate::system::HOLD_KEYS {
            assert!(Chord::parse(name).is_some(), "{name}");
        }
    }
}
