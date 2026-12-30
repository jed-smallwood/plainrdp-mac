//! What the keyboard does in a session: Mac habits in, the keys the remote
//! computer expects out. See "Keyboard" in DESIGN.md.
//!
//! Command isn't sent when it goes down, but with the next key, as Ctrl. The
//! left Option key waits too, since it may turn out to be Option+Left. The
//! other modifiers are sent as they're pressed.

use std::collections::BTreeSet;

/// Mac virtual key codes: positions on the keyboard.
mod code {
    pub const DELETE: u16 = 0x33;
    pub const SHIFT_L: u16 = 0x38;
    pub const OPTION_L: u16 = 0x3A;
    pub const CONTROL_L: u16 = 0x3B;
    pub const SHIFT_R: u16 = 0x3C;
    pub const OPTION_R: u16 = 0x3D;
    pub const CONTROL_R: u16 = 0x3E;
    pub const COMMAND_L: u16 = 0x37;
    pub const HOME: u16 = 0x73;
    pub const FORWARD_DELETE: u16 = 0x75;
    pub const END: u16 = 0x77;
    pub const LEFT: u16 = 0x7B;
    pub const RIGHT: u16 = 0x7C;
    pub const DOWN: u16 = 0x7D;
    pub const UP: u16 = 0x7E;
}
use code::*;

const CTRL: u16 = CONTROL_L;
const ALT: u16 = OPTION_L;
/// WinPR takes the Command key for the Windows key.
const WIN: u16 = COMMAND_L;

/// `NSEventModifierFlags`, with the bits that tell left from right.
mod flag {
    pub const SHIFT: u64 = 1 << 17;
    pub const CONTROL: u64 = 1 << 18;
    pub const OPTION: u64 = 1 << 19;
    pub const COMMAND: u64 = 1 << 20;
    pub const LEFT_CONTROL: u64 = 0x1;
    pub const LEFT_SHIFT: u64 = 0x2;
    pub const RIGHT_SHIFT: u64 = 0x4;
    pub const LEFT_OPTION: u64 = 0x20;
    pub const RIGHT_OPTION: u64 = 0x40;
    pub const RIGHT_CONTROL: u64 = 0x2000;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub code: u16,
    pub down: bool,
    pub repeat: bool,
}

/// The modifiers held on the Mac, as (left, right).
#[derive(Clone, Copy, Default)]
struct Held {
    shift: (bool, bool),
    control: (bool, bool),
    option: (bool, bool),
    command: bool,
}

impl Held {
    fn from(flags: u64) -> Self {
        let sides = |any: u64, left: u64, right: u64| {
            if flags & any == 0 {
                return (false, false);
            }
            let sides = (flags & left != 0, flags & right != 0);
            // Screen sharing doesn't say which side.
            if sides == (false, false) { (true, false) } else { sides }
        };
        Self {
            shift: sides(flag::SHIFT, flag::LEFT_SHIFT, flag::RIGHT_SHIFT),
            control: sides(flag::CONTROL, flag::LEFT_CONTROL, flag::RIGHT_CONTROL),
            option: sides(flag::OPTION, flag::LEFT_OPTION, flag::RIGHT_OPTION),
            command: flags & flag::COMMAND != 0,
        }
    }

    fn control(&self) -> bool {
        self.control.0 || self.control.1
    }
}

#[derive(Default)]
pub struct Keyboard {
    held: Held,
    /// What's down on the remote computer.
    down: BTreeSet<u16>,
    /// Ctrl went down for a Command-click.
    click_ctrl: bool,
    /// Ctrl is let go for a Control-click, which is a right click.
    ctrl_lifted: bool,
    out: Vec<Key>,
}

impl Keyboard {
    fn set(&mut self, code: u16, down: bool) {
        let changed = if down {
            self.down.insert(code)
        } else {
            self.down.remove(&code)
        };
        if changed {
            self.out.push(Key {
                code,
                down,
                repeat: false,
            });
        }
    }

    fn take(&mut self) -> Vec<Key> {
        std::mem::take(&mut self.out)
    }

    fn sync(&mut self, flags: u64) {
        let before = std::mem::replace(&mut self.held, Held::from(flags));
        let held = self.held;
        if held.command != before.command {
            // The Mac doesn't say when keys are let go while Command is held.
            self.release_keys();
        }
        self.set(SHIFT_L, held.shift.0);
        self.set(SHIFT_R, held.shift.1);
        self.set(CONTROL_L, (held.control.0 && !self.ctrl_lifted) || self.click_ctrl);
        self.set(CONTROL_R, held.control.1 && !self.ctrl_lifted);
        self.set(OPTION_R, held.option.1);
        if !held.option.0 {
            self.set(ALT, false);
        }
    }

    fn release_keys(&mut self) {
        const MODIFIERS: [u16; 6] = [SHIFT_L, SHIFT_R, CONTROL_L, CONTROL_R, OPTION_L, OPTION_R];
        let keys: Vec<u16> = self.down.iter().copied().filter(|k| !MODIFIERS.contains(k)).collect();
        for key in keys {
            self.set(key, false);
        }
    }

    /// Presses a key with exactly these of Ctrl, Alt and Win, and lets go.
    fn tap(&mut self, with: &[u16], code: u16) {
        let lifted: Vec<u16> = [CONTROL_L, CONTROL_R, ALT]
            .into_iter()
            .filter(|m| self.down.contains(m) && !with.contains(m))
            .collect();
        let added: Vec<u16> = with.iter().copied().filter(|m| !self.down.contains(m)).collect();
        // Added first: letting go of Alt alone would open a menu.
        for &m in &added {
            self.set(m, true);
        }
        for &m in &lifted {
            self.set(m, false);
        }
        self.set(code, false);
        self.set(code, true);
        self.set(code, false);
        for &m in &lifted {
            self.set(m, true);
        }
        for &m in added.iter().rev() {
            self.set(m, false);
        }
    }

    /// A modifier went down or up.
    pub fn modifiers(&mut self, flags: u64) -> Vec<Key> {
        self.sync(flags);
        self.take()
    }

    pub fn key_down(&mut self, code: u16, repeat: bool, flags: u64) -> Vec<Key> {
        self.sync(flags);
        let option = self.held.option.0;
        if self.held.command && self.held.control() {
            self.tap(&[WIN], code);
        } else if self.held.command {
            match code {
                LEFT => self.tap(&[], HOME),
                RIGHT => self.tap(&[], END),
                UP => self.tap(&[CTRL], HOME),
                DOWN => self.tap(&[CTRL], END),
                _ if option => self.tap(&[CTRL, ALT], code),
                _ => self.tap(&[CTRL], code),
            }
        } else if option && matches!(code, LEFT | RIGHT | DELETE | FORWARD_DELETE) {
            self.tap(&[CTRL], code);
        } else {
            if option {
                self.set(ALT, true);
            }
            if repeat && self.down.contains(&code) {
                self.out.push(Key {
                    code,
                    down: true,
                    repeat: true,
                });
            } else {
                self.set(code, true);
            }
        }
        self.take()
    }

    pub fn key_up(&mut self, code: u16) -> Vec<Key> {
        self.set(code, false);
        self.take()
    }

    /// Before a mouse button goes down. Also says whether a left click should
    /// be a right click.
    pub fn before_click(&mut self, flags: u64) -> (Vec<Key>, bool) {
        self.sync(flags);
        let right = self.held.control() && !self.held.command;
        if right {
            self.ctrl_lifted = true;
        } else if self.held.command {
            self.click_ctrl = true;
        }
        if self.held.option.0 {
            self.set(ALT, true);
        }
        self.sync(flags);
        (self.take(), right)
    }

    /// After it has come up.
    pub fn after_click(&mut self, flags: u64) -> Vec<Key> {
        self.click_ctrl = false;
        self.ctrl_lifted = false;
        self.sync(flags);
        self.take()
    }

    /// Lets go of everything, such as when the window loses the focus.
    pub fn release_all(&mut self) -> Vec<Key> {
        self.release_keys();
        self.click_ctrl = false;
        self.ctrl_lifted = false;
        self.sync(0);
        self.take()
    }

    /// The Windows key by itself.
    pub fn windows_key(&mut self) -> Vec<Key> {
        self.tap(&[], WIN);
        self.take()
    }

    pub fn ctrl_alt_del(&mut self) -> Vec<Key> {
        self.tap(&[CTRL, ALT], FORWARD_DELETE);
        self.take()
    }
}

/// Whether the app keeps a Command shortcut for itself. `key` is what it
/// types without modifiers, so that Q is Q on any layout.
pub fn is_reserved(key: &str, flags: u64) -> bool {
    match key.to_lowercase().as_str() {
        "q" | "h" | "m" | "w" | "," | "`" => flags & flag::CONTROL == 0,
        // Between tabs: Shift+Cmd+[ and ].
        "{" | "}" => flags & flag::CONTROL == 0,
        // The Mac's shortcut for full screen, and the Overview.
        "f" | "o" => flags & flag::CONTROL != 0,
        // Type the desktop login.
        "l" => flags & flag::OPTION != 0 && flags & flag::CONTROL == 0,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: u16 = 0x08;
    const SHIFT: u64 = flag::SHIFT | flag::LEFT_SHIFT;
    const CONTROL: u64 = flag::CONTROL | flag::LEFT_CONTROL;
    const OPTION: u64 = flag::OPTION | flag::LEFT_OPTION;
    const ALTGR: u64 = flag::OPTION | flag::RIGHT_OPTION;
    const COMMAND: u64 = flag::COMMAND | 0x8;

    /// Such as "+3b +8 -8 -3b"; a repeat is "=8".
    fn show(keys: Vec<Key>) -> String {
        let one = |k: &Key| {
            format!(
                "{}{:x}",
                if k.repeat {
                    '='
                } else if k.down {
                    '+'
                } else {
                    '-'
                },
                k.code
            )
        };
        keys.iter().map(one).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn plain_keys_go_through() {
        let mut k = Keyboard::default();
        assert_eq!(show(k.key_down(C, false, 0)), "+8");
        assert_eq!(show(k.key_down(C, true, 0)), "=8");
        assert_eq!(show(k.key_up(C)), "-8");
        assert_eq!(show(k.key_up(C)), "");
    }

    #[test]
    fn command_is_ctrl() {
        let mut k = Keyboard::default();
        assert_eq!(show(k.modifiers(COMMAND)), "", "nothing by itself");
        assert_eq!(show(k.key_down(C, false, COMMAND)), "+3b +8 -8 -3b");
        assert_eq!(show(k.modifiers(0)), "");
        // Copy in a Linux terminal.
        assert_eq!(show(k.modifiers(COMMAND | SHIFT)), "+38");
        assert_eq!(show(k.key_down(C, false, COMMAND | SHIFT)), "+3b +8 -8 -3b");
        assert_eq!(show(k.modifiers(0)), "-38");
    }

    #[test]
    fn control_stays_ctrl() {
        let mut k = Keyboard::default();
        assert_eq!(show(k.modifiers(CONTROL)), "+3b");
        assert_eq!(show(k.key_down(C, false, CONTROL)), "+8");
        assert_eq!(show(k.key_up(C)), "-8");
        assert_eq!(show(k.modifiers(0)), "-3b");
    }

    #[test]
    fn control_command_is_win() {
        let mut k = Keyboard::default();
        assert_eq!(show(k.modifiers(CONTROL | COMMAND)), "+3b");
        assert_eq!(show(k.key_down(C, false, CONTROL | COMMAND)), "+37 -3b +8 -8 +3b -37");
        assert_eq!(show(k.modifiers(0)), "-3b");
    }

    #[test]
    fn moves_through_text_like_a_mac() {
        let mut k = Keyboard::default();
        assert_eq!(show(k.key_down(LEFT, false, COMMAND)), "+73 -73");
        assert_eq!(show(k.key_down(DOWN, false, COMMAND)), "+3b +77 -77 -3b");
        k.modifiers(0);
        assert_eq!(show(k.modifiers(OPTION)), "", "Option waits");
        assert_eq!(show(k.key_down(LEFT, false, OPTION)), "+3b +7b -7b -3b");
        assert_eq!(show(k.modifiers(0)), "");
        // Selecting to the start of the line.
        assert_eq!(show(k.key_down(LEFT, false, COMMAND | SHIFT)), "+38 +73 -73");
    }

    #[test]
    fn option_is_alt() {
        let mut k = Keyboard::default();
        k.modifiers(OPTION);
        assert_eq!(show(k.key_down(C, false, OPTION)), "+3a +8");
        assert_eq!(show(k.key_up(C)), "-8");
        // Alt is already down here, and mustn't be let go alone.
        assert_eq!(show(k.key_down(LEFT, false, OPTION)), "+3b -3a +7b -7b +3a -3b");
        assert_eq!(show(k.modifiers(0)), "-3a");
        assert_eq!(show(k.modifiers(ALTGR)), "+3d", "the right one doesn't wait");
        assert_eq!(show(k.key_down(LEFT, false, ALTGR)), "+7b");
    }

    #[test]
    fn nothing_sticks() {
        let mut k = Keyboard::default();
        k.key_down(C, false, 0);
        // C is let go while Command is held, which the Mac doesn't tell.
        assert_eq!(show(k.modifiers(COMMAND)), "-8");
        k.modifiers(0);
        k.key_down(C, false, CONTROL | SHIFT);
        assert_eq!(show(k.release_all()), "-8 -38 -3b");
        assert_eq!(show(k.release_all()), "");
        // A modifier let go while another app had the keyboard.
        k.modifiers(SHIFT);
        assert_eq!(show(k.key_down(C, false, 0)), "-38 +8");
    }

    #[test]
    fn clicks() {
        let mut k = Keyboard::default();
        k.modifiers(COMMAND);
        let (keys, right) = k.before_click(COMMAND);
        assert_eq!((show(keys).as_str(), right), ("+3b", false));
        assert_eq!(show(k.after_click(COMMAND)), "-3b");
        k.modifiers(0);
        assert_eq!(show(k.modifiers(CONTROL)), "+3b");
        let (keys, right) = k.before_click(CONTROL);
        assert_eq!((show(keys).as_str(), right), ("-3b", true));
        assert_eq!(show(k.after_click(CONTROL)), "+3b");
        assert_eq!(show(k.modifiers(0)), "-3b");
    }

    #[test]
    fn sides_that_arent_told_are_left() {
        let mut k = Keyboard::default();
        assert_eq!(show(k.modifiers(flag::SHIFT)), "+38");
        assert_eq!(show(k.modifiers(0)), "-38");
    }

    #[test]
    fn the_app_keeps_a_few() {
        assert!(is_reserved("q", COMMAND) && is_reserved("Q", COMMAND | SHIFT) && is_reserved("f", COMMAND | CONTROL));
        assert!(!is_reserved("c", COMMAND) && !is_reserved("f", COMMAND) && !is_reserved("q", COMMAND | CONTROL));
    }
}
