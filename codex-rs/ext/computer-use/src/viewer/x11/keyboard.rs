use std::collections::HashMap;

use anyhow::Result;
use anyhow::ensure;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

const SHIFT_L: u32 = 0xffe1;
const CONTROL_L: u32 = 0xffe3;
const ALT_L: u32 = 0xffe9;
const SUPER_L: u32 = 0xffeb;

pub(super) struct Keyboard {
    symbols: HashMap<u32, (u8, bool)>,
}

impl Keyboard {
    pub(super) fn load(connection: &RustConnection) -> Result<Self> {
        let setup = connection.setup();
        let count = setup.max_keycode - setup.min_keycode + 1;
        let mapping = connection
            .get_keyboard_mapping(setup.min_keycode, count)?
            .reply()?;
        let stride = usize::from(mapping.keysyms_per_keycode);
        ensure!(
            stride > 0 && mapping.keysyms.len() == usize::from(count) * stride,
            "invalid private keyboard mapping"
        );
        Ok(Self::from_mapping(
            setup.min_keycode,
            stride,
            &mapping.keysyms,
        ))
    }

    pub(super) fn from_mapping(first: u8, stride: usize, keysyms: &[u32]) -> Self {
        let mut symbols = HashMap::new();
        // Use only plain and Shift levels in the first group. Prefer plain keys over shifted duplicates.
        for level in [0, 1] {
            for (code, row) in (first..=u8::MAX).zip(keysyms.chunks_exact(stride)) {
                if let Some(&symbol) = row.get(level)
                    && symbol != 0
                {
                    symbols.entry(symbol).or_insert((code, level == 1));
                }
            }
        }
        Self { symbols }
    }

    pub(super) fn chord(
        &self,
        key: &str,
        ctrl: bool,
        alt: bool,
        shift: bool,
        meta: bool,
    ) -> Option<Vec<u8>> {
        let symbol = keysym(key)?;
        let &(code, shifted) = self.symbols.get(&symbol)?;
        // Text already includes the browser layout's Shift/Caps Lock effect. Preserve Shift for selection during navigation.
        let use_shift = shifted || (symbol >= 0xff00 && shift);
        let mut chord = Vec::with_capacity(5);
        for (needed, modifier) in [
            (ctrl, CONTROL_L),
            (alt, ALT_L),
            (meta, SUPER_L),
            (use_shift, SHIFT_L),
        ] {
            if needed {
                let &(modifier_code, false) = self.symbols.get(&modifier)? else {
                    return None;
                };
                chord.push(modifier_code);
            }
        }
        chord.push(code);
        Some(chord)
    }
}

fn keysym(key: &str) -> Option<u32> {
    Some(match key {
        "Backspace" => 0xff08,
        "Tab" => 0xff09,
        "Enter" => 0xff0d,
        "Escape" => 0xff1b,
        "Home" => 0xff50,
        "ArrowLeft" => 0xff51,
        "ArrowUp" => 0xff52,
        "ArrowRight" => 0xff53,
        "ArrowDown" => 0xff54,
        "PageUp" => 0xff55,
        "PageDown" => 0xff56,
        "End" => 0xff57,
        "Insert" => 0xff63,
        "Delete" => 0xffff,
        _ => {
            let mut chars = key.chars();
            let ch = chars.next()?;
            if chars.next().is_some() || ch.is_control() || ch > '\u{ff}' {
                return None;
            }
            u32::from(ch)
        }
    })
}
