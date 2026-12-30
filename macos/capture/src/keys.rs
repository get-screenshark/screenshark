//! Labels for key presses, as the Swift app showed them: symbols for special keys, the typed
//! character otherwise, and the key's letter for ⌃/⌥ combinations (whose typed character is a
//! control code or a symbol like "∂"). Runs on the event tap's thread, so it uses no AppKit.

/// Special keys by macOS virtual key code.
fn special(code: i64) -> Option<&'static str> {
    Some(match code {
        36 => "⏎",
        76 => "⌤",
        48 => "⇥",
        49 => "Space",
        51 => "⌫",
        117 => "⌦",
        53 => "⎋",
        123 => "←",
        124 => "→",
        125 => "↓",
        126 => "↑",
        115 => "↖",
        119 => "↘",
        116 => "⇞",
        121 => "⇟",
        122 => "F1",
        120 => "F2",
        99 => "F3",
        118 => "F4",
        96 => "F5",
        97 => "F6",
        98 => "F7",
        100 => "F8",
        101 => "F9",
        109 => "F10",
        103 => "F11",
        111 => "F12",
        _ => return None,
    })
}

/// The US ANSI layout's character for a key code.
fn ansi(code: i64) -> Option<&'static str> {
    Some(match code {
        0 => "A",
        11 => "B",
        8 => "C",
        2 => "D",
        14 => "E",
        3 => "F",
        5 => "G",
        4 => "H",
        34 => "I",
        38 => "J",
        40 => "K",
        37 => "L",
        46 => "M",
        45 => "N",
        31 => "O",
        35 => "P",
        12 => "Q",
        15 => "R",
        1 => "S",
        17 => "T",
        32 => "U",
        9 => "V",
        13 => "W",
        7 => "X",
        16 => "Y",
        6 => "Z",
        29 => "0",
        18 => "1",
        19 => "2",
        20 => "3",
        21 => "4",
        23 => "5",
        22 => "6",
        26 => "7",
        28 => "8",
        25 => "9",
        27 => "-",
        24 => "=",
        33 => "[",
        30 => "]",
        42 => "\\",
        41 => ";",
        39 => "'",
        43 => ",",
        47 => ".",
        44 => "/",
        50 => "`",
        _ => return None,
    })
}

/// The label for key `code` that typed `typed`, with ⌃ or ⌥ held if `combo`.
pub(crate) fn label(code: i64, typed: &str, combo: bool) -> String {
    if let Some(s) = special(code) {
        return s.into();
    }
    if combo && let Some(base) = ansi(code) {
        return base.into();
    }
    if !typed.is_empty() && typed.chars().all(|c| c as u32 >= 32 && c as u32 != 127) {
        return typed.to_uppercase();
    }
    ansi(code).map_or_else(|| format!("Key {code}"), Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_keys_as_the_mac_app() {
        assert_eq!(label(36, "\r", false), "⏎");
        assert_eq!(label(0, "a", false), "A");
        assert_eq!(label(2, "∂", true), "D");
        assert_eq!(label(8, "\u{3}", true), "C");
        assert_eq!(label(0, "å", false), "Å");
        assert_eq!(label(200, "", false), "Key 200");
    }
}
