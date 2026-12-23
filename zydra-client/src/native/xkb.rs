// SPDX-License-Identifier: AGPL-3.0-only
//! The keyboard on X11 as the XKEYBOARD extension describes it: each key's
//! groups (layouts) and levels, and which modifiers pick a level (Shift,
//! AltGr, Caps Lock, Num Lock). The extension tells the group in effect in
//! the event's state, bits 13 and 14, once the client asked to use it.

use anyhow::Context as _;
use x11rb::protocol::xkb::{self, ConnectionExt as _, KeySymMap, KeyType};
use x11rb::rust_connection::RustConnection;

pub struct Keymap {
    first: u8,
    types: Vec<KeyType>,
    keys: Vec<KeySymMap>,
}

const DEVICE: fn() -> xkb::DeviceSpec = || xkb::ID::USE_CORE_KBD.into();

/// Turns the extension on and asks for word of a changed keyboard.
pub fn enable(conn: &RustConnection) -> anyhow::Result<()> {
    anyhow::ensure!(conn.xkb_use_extension(1, 0)?.reply().context("no XKEYBOARD extension")?.supported, "no XKEYBOARD extension");
    let events = xkb::EventType::NEW_KEYBOARD_NOTIFY | xkb::EventType::MAP_NOTIFY;
    let map = xkb::MapPart::KEY_TYPES | xkb::MapPart::KEY_SYMS;
    // A held key repeats its press alone, so it reads as held.
    let (held, none) = (xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT, xkb::BoolCtrl::from(0u32));
    conn.xkb_per_client_flags(DEVICE(), held, held, none, none, none)?.reply()?;
    conn.xkb_select_events(DEVICE(), xkb::EventType::from(0u16), events, map, map, &xkb::SelectEventsAux::new())?.check()?;
    Ok(())
}

impl Keymap {
    pub fn load(conn: &RustConnection) -> anyhow::Result<Self> {
        let parts = xkb::MapPart::KEY_TYPES | xkb::MapPart::KEY_SYMS;
        let none = xkb::MapPart::from(0u16);
        let reply = conn.xkb_get_map(DEVICE(), parts, none, 0, 0, 0, 0, 0, 0, 0, 0, xkb::VMod::from(0u16), 0, 0, 0, 0, 0, 0)?.reply()?;
        Ok(Self { first: reply.first_key_sym, types: reply.map.types_rtrn.context("no key types")?, keys: reply.map.syms_rtrn.context("no keysyms")? })
    }

    /// The keysym of key `code` with `state` (an event's modifiers and
    /// group).
    pub fn keysym(&self, code: u8, state: u16) -> Option<u32> {
        let key = self.keys.get(usize::from(code.checked_sub(self.first)?))?;
        let groups = key.group_info & 0x0f;
        if groups == 0 {
            return None;
        }
        // A group past the key's own: wrapped, or as the key says, the
        // last or a fixed one.
        let group = (state >> 13) as u8 & 3;
        let group = match key.group_info & 0xc0 {
            _ if group < groups => group,
            0x40 => groups - 1,
            0x80 => Some(key.group_info >> 4 & 3).filter(|group| *group < groups).unwrap_or(0),
            _ => group % groups,
        };
        let kind = self.types.get(usize::from(key.kt_index[usize::from(group)]))?;
        let held = state & 0xff & u16::from(kind.mods_mask);
        let level = kind.map.iter().find(|entry| entry.active && u16::from(entry.mods_mask) == held).map_or(0, |entry| entry.level);
        let at = |level: u8| key.syms.get(usize::from(group) * usize::from(key.width) + usize::from(level)).copied().filter(|sym| *sym != 0);
        let sym = at(level)?;
        // Caps Lock where the key's type leaves it out capitalises, as Xlib
        // does.
        if state & 2 != 0 && u16::from(kind.mods_mask) & 2 == 0 {
            return Some(xkeysym::Keysym::new(sym).key_char().filter(|character| character.is_lowercase()).and_then(|character| character.to_uppercase().next()).map_or(sym, |character| if (character as u32) < 0x100 { character as u32 } else { 0x0100_0000 | character as u32 }));
        }
        Some(sym)
    }
}

#[cfg(test)]
mod tests {
    use x11rb::protocol::xkb::KTMapEntry;
    use x11rb::protocol::xproto::ModMask;

    use super::*;

    const SHIFT: u16 = 1;
    const LOCK: u16 = 2;
    const ALTGR: u16 = 0x80;
    const GROUP_2: u16 = 1 << 13;

    fn kind(mask: u16, levels: &[(u16, u8)]) -> KeyType {
        let mods = |mods: u16| ModMask::from(mods);
        let map = levels.iter().map(|&(held, level)| KTMapEntry { active: true, mods_mask: mods(held), level, mods_mods: mods(held), mods_vmods: 0u16.into() }).collect();
        KeyType { mods_mask: mods(mask), mods_mods: mods(mask), mods_vmods: 0u16.into(), num_levels: 4, has_preserve: false, map, preserve: Vec::new() }
    }

    /// Two layouts, German and Russian, on the keys Q (24) and 7 (16), and
    /// Return (36), which has one group.
    fn german_and_russian() -> Keymap {
        let types = vec![
            kind(0, &[]),
            kind(SHIFT, &[(SHIFT, 1)]),
            kind(SHIFT | LOCK, &[(SHIFT, 1), (LOCK, 1)]),
            kind(SHIFT | LOCK | ALTGR, &[(SHIFT, 1), (LOCK, 1), (ALTGR, 2), (SHIFT | ALTGR, 3)]),
        ];
        let empty = || KeySymMap { kt_index: [0; 4], group_info: 0, width: 0, syms: Vec::new() };
        let mut keys: Vec<KeySymMap> = (8..=36).map(|_| empty()).collect();
        keys[24 - 8] = KeySymMap { kt_index: [3, 2, 0, 0], group_info: 2, width: 4, syms: vec!['q' as u32, 'Q' as u32, '@' as u32, 0x07d9, 0x06ca, 0x06ea, 0, 0] };
        keys[16 - 8] = KeySymMap { kt_index: [3, 1, 0, 0], group_info: 2, width: 4, syms: vec!['7' as u32, '/' as u32, '{' as u32, 0, '7' as u32, '?' as u32, 0, 0] };
        keys[36 - 8] = KeySymMap { kt_index: [0; 4], group_info: 1, width: 1, syms: vec![0xff0d] };
        Keymap { first: 8, types, keys }
    }

    #[test]
    fn altgr_and_the_second_layout_type_what_the_keys_say() {
        let map = german_and_russian();
        let typed = |code, state| map.keysym(code, state).and_then(|sym| xkeysym::Keysym::new(sym).key_char());
        assert_eq!(typed(24, 0), Some('q'));
        assert_eq!(typed(24, SHIFT), Some('Q'));
        assert_eq!(typed(24, LOCK), Some('Q'));
        assert_eq!(typed(24, ALTGR), Some('@'), "AltGr+Q");
        assert_eq!(typed(16, ALTGR), Some('{'), "AltGr+7");
        assert_eq!(typed(24, GROUP_2), Some('й'), "the second layout");
        assert_eq!(typed(24, GROUP_2 | SHIFT), Some('Й'));
        assert_eq!(typed(16, GROUP_2 | SHIFT), Some('?'));
        assert_eq!(map.keysym(36, GROUP_2), Some(0xff0d), "a key with one group has it in every layout");
        assert_eq!(typed(24, 4 | SHIFT), Some('Q'), "Ctrl picks no level");
        assert_eq!(map.keysym(9, 0), None);
    }
}
