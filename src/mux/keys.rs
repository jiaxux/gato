//! Key name and token encoder translating tmux-style key names and
//! [`crate::agents::KeyToken`] values into raw PTY byte sequences.
//!
//! Used by the native mux daemon (`SendKeys` / `Paste`) so callers can deliver
//! named keys, control chords, modified navigation keys, and bracketed pastes
//! directly onto the PTY master fd with zero `tmux` forks.

use crate::agents::KeyToken;

const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";

/// Split leading tmux modifier prefixes (`C-`, `M-`, `S-`) in any order.
fn split_mods(mut name: &str) -> (bool, bool, bool, &str) {
    let (mut ctrl, mut alt, mut shift) = (false, false, false);
    loop {
        if let Some(r) = name
            .strip_prefix("C-")
            .or_else(|| name.strip_prefix("Ctrl-"))
        {
            ctrl = true;
            name = r;
        } else if let Some(r) = name
            .strip_prefix("M-")
            .or_else(|| name.strip_prefix("Alt-"))
        {
            alt = true;
            name = r;
        } else if let Some(r) = name
            .strip_prefix("S-")
            .or_else(|| name.strip_prefix("Shift-"))
        {
            shift = true;
            name = r;
        } else {
            break;
        }
    }
    (ctrl, alt, shift, name)
}

/// Encode a single tmux-style named key (e.g. `"Enter"`, `"Up"`, `"C-c"`,
/// `"M-x"`, `"S-Up"`, `"BTab"`, `"PPage"`, `"F5"`) into raw terminal bytes.
///
/// Unmodified cursor/Home/End keys honor `application_cursor` (DECCKM):
/// `ESC O <fin>` when `true`, `ESC [ <fin>` when `false`.
///
/// Returns an empty `Vec` if `name` is not a recognized key name.
pub fn encode_named_key(name: &str, application_cursor: bool) -> Vec<u8> {
    if name.is_empty() {
        return Vec::new();
    }

    let (ctrl, alt, shift, base) = split_mods(name);
    let modp = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let has_mod = modp != 1;

    let meta = |v: Vec<u8>| -> Vec<u8> {
        if alt {
            let mut out = Vec::with_capacity(v.len() + 1);
            out.push(0x1b);
            out.extend_from_slice(&v);
            out
        } else {
            v
        }
    };

    // Cursor + Home/End keys: SS3 vs CSI by DECCKM when unmodified;
    // CSI 1;<modp><fin> when modified.
    if let Some(fin) = match base {
        "Up" => Some(b'A'),
        "Down" => Some(b'B'),
        "Right" => Some(b'C'),
        "Left" => Some(b'D'),
        "Home" => Some(b'H'),
        "End" => Some(b'F'),
        _ => None,
    } {
        if has_mod {
            return format!("\x1b[1;{modp}{}", fin as char).into_bytes();
        }
        return if application_cursor {
            vec![0x1b, b'O', fin]
        } else {
            vec![0x1b, b'[', fin]
        };
    }

    // Editing block (`CSI n ~` / `CSI n ; modp ~`). Not affected by DECCKM.
    if let Some(n) = match base {
        "IC" | "Insert" => Some(2),
        "DC" | "Delete" => Some(3),
        "PPage" | "PageUp" => Some(5),
        "NPage" | "PageDown" => Some(6),
        _ => None,
    } {
        return if has_mod {
            format!("\x1b[{n};{modp}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        };
    }

    // Function keys F1-F12.
    if let Some(rest) = base.strip_prefix('F') {
        if let Ok(n) = rest.parse::<u8>() {
            if (1..=4).contains(&n) {
                let fin = b'P' + (n - 1);
                return if has_mod {
                    format!("\x1b[1;{modp}{}", fin as char).into_bytes()
                } else {
                    vec![0x1b, b'O', fin]
                };
            }
            let code = match n {
                5 => 15,
                6 => 17,
                7 => 18,
                8 => 19,
                9 => 20,
                10 => 21,
                11 => 23,
                12 => 24,
                _ => return Vec::new(),
            };
            return if has_mod {
                format!("\x1b[{code};{modp}~").into_bytes()
            } else {
                format!("\x1b[{code}~").into_bytes()
            };
        }
    }

    match base {
        "Enter" | "Return" | "KPEnter" => meta(vec![b'\r']),
        "Tab" => {
            if shift && !ctrl {
                meta(b"\x1b[Z".to_vec())
            } else {
                meta(vec![b'\t'])
            }
        }
        "BTab" => meta(b"\x1b[Z".to_vec()),
        "BSpace" | "Backspace" => {
            if ctrl {
                meta(vec![0x08])
            } else {
                meta(vec![0x7f])
            }
        }
        "Escape" | "Esc" => meta(vec![0x1b]),
        "Space" => {
            if ctrl {
                meta(vec![0x00])
            } else {
                meta(vec![b' '])
            }
        }
        _ => {
            // Single-character keys with Ctrl and/or Alt modifiers.
            let b = base.as_bytes();
            if b.len() == 1 {
                let c = b[0];
                if ctrl {
                    let ctrl_byte = match c {
                        b'@' | b' ' => Some(0x00),
                        b'a'..=b'z' | b'A'..=b'Z' => Some(c.to_ascii_lowercase() & 0x1f),
                        b'[' => Some(0x1b),
                        b'\\' => Some(0x1c),
                        b']' => Some(0x1d),
                        b'^' => Some(0x1e),
                        b'_' => Some(0x1f),
                        b'?' => Some(0x7f),
                        _ => None,
                    };
                    if let Some(code) = ctrl_byte {
                        return meta(vec![code]);
                    }
                } else if alt && c.is_ascii_graphic() {
                    let ch = if shift { c.to_ascii_uppercase() } else { c };
                    return vec![0x1b, ch];
                } else if shift && c.is_ascii_alphabetic() {
                    return vec![c.to_ascii_uppercase()];
                }
            }
            Vec::new()
        }
    }
}

/// Encode a single [`KeyToken`] into raw PTY bytes.
pub fn encode_key_token(token: KeyToken, application_cursor: bool) -> Vec<u8> {
    match token {
        KeyToken::Literal(s) => s.as_bytes().to_vec(),
        KeyToken::Named(name) => {
            let encoded = encode_named_key(name, application_cursor);
            if encoded.is_empty() {
                name.as_bytes().to_vec()
            } else {
                encoded
            }
        }
    }
}

/// Encode a slice of [`KeyToken`] values into a concatenated PTY byte buffer.
pub fn encode_key_tokens(tokens: &[KeyToken], application_cursor: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for &token in tokens {
        out.extend_from_slice(&encode_key_token(token, application_cursor));
    }
    out
}

/// Encode a `SendKeys` token string matching `tmux send-keys` semantics:
///
/// - When `literal` is `true`, returns the raw UTF-8 bytes verbatim.
/// - When `literal` is `false`, attempts [`encode_named_key`] first and falls
///   back to literal UTF-8 bytes if the string is not a recognized key name.
pub fn encode_tmux_key_or_literal(token: &str, literal: bool, application_cursor: bool) -> Vec<u8> {
    if literal {
        return token.as_bytes().to_vec();
    }
    let encoded = encode_named_key(token, application_cursor);
    if encoded.is_empty() {
        token.as_bytes().to_vec()
    } else {
        encoded
    }
}

/// Wrap `bytes` in DECSET 2004 bracketed-paste markers (`ESC [ 200 ~` ..
/// `ESC [ 201 ~`). Any embedded closing marker (`ESC [ 201 ~`) inside `bytes`
/// — including nested constructions such as `\x1b[\x1b[201~201~` — is stripped
/// iteratively so pasted text cannot break out of bracketed paste mode.
pub fn wrap_bracketed_paste(bytes: &[u8]) -> Vec<u8> {
    let start_len = BRACKETED_PASTE_START.len();
    let end_len = BRACKETED_PASTE_END.len();
    let mut out = Vec::with_capacity(bytes.len() + start_len + end_len);
    out.extend_from_slice(BRACKETED_PASTE_START);

    // Push byte-by-byte and truncate whenever the body ends with `ESC [ 201 ~`.
    // Runs in O(N) time and collapses arbitrarily nested breakout sequences.
    for &b in bytes {
        out.push(b);
        if out.len() >= start_len + end_len && out[out.len() - end_len..] == *BRACKETED_PASTE_END {
            out.truncate(out.len() - end_len);
        }
    }

    out.extend_from_slice(BRACKETED_PASTE_END);
    out
}

/// Encode pasted bytes according to whether the target pane has bracketed
/// paste mode (DECSET 2004) enabled.
pub fn encode_paste(bytes: &[u8], bracketed_paste: bool) -> Vec<u8> {
    if bracketed_paste {
        wrap_bracketed_paste(bytes)
    } else {
        bytes.to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_basic_named_keys() {
        assert_eq!(encode_named_key("Enter", false), b"\r");
        assert_eq!(encode_named_key("Escape", false), b"\x1b");
        assert_eq!(encode_named_key("Tab", false), b"\t");
        assert_eq!(encode_named_key("BTab", false), b"\x1b[Z");
        assert_eq!(encode_named_key("S-Tab", false), b"\x1b[Z");
        assert_eq!(encode_named_key("BSpace", false), b"\x7f");
        assert_eq!(encode_named_key("Space", false), b" ");
    }

    #[test]
    fn encodes_arrows_and_home_end_with_decckm() {
        assert_eq!(encode_named_key("Up", false), b"\x1b[A");
        assert_eq!(encode_named_key("Up", true), b"\x1bOA");
        assert_eq!(encode_named_key("Down", false), b"\x1b[B");
        assert_eq!(encode_named_key("Down", true), b"\x1bOB");
        assert_eq!(encode_named_key("Right", false), b"\x1b[C");
        assert_eq!(encode_named_key("Right", true), b"\x1bOC");
        assert_eq!(encode_named_key("Left", false), b"\x1b[D");
        assert_eq!(encode_named_key("Left", true), b"\x1bOD");
        assert_eq!(encode_named_key("Home", false), b"\x1b[H");
        assert_eq!(encode_named_key("Home", true), b"\x1bOH");
        assert_eq!(encode_named_key("End", false), b"\x1b[F");
        assert_eq!(encode_named_key("End", true), b"\x1bOF");

        // Modified arrows ignore DECCKM and carry xterm modifier param.
        assert_eq!(encode_named_key("S-Up", false), b"\x1b[1;2A");
        assert_eq!(encode_named_key("S-Up", true), b"\x1b[1;2A");
        assert_eq!(encode_named_key("C-Right", true), b"\x1b[1;5C");
        assert_eq!(encode_named_key("M-Left", false), b"\x1b[1;3D");
    }

    #[test]
    fn encodes_editing_and_function_keys() {
        assert_eq!(encode_named_key("IC", false), b"\x1b[2~");
        assert_eq!(encode_named_key("DC", false), b"\x1b[3~");
        assert_eq!(encode_named_key("PPage", false), b"\x1b[5~");
        assert_eq!(encode_named_key("PageUp", false), b"\x1b[5~");
        assert_eq!(encode_named_key("NPage", false), b"\x1b[6~");
        assert_eq!(encode_named_key("PageDown", false), b"\x1b[6~");
        assert_eq!(encode_named_key("F1", false), b"\x1bOP");
        assert_eq!(encode_named_key("F4", false), b"\x1bOS");
        assert_eq!(encode_named_key("F5", false), b"\x1b[15~");
        assert_eq!(encode_named_key("F12", false), b"\x1b[24~");
        assert_eq!(encode_named_key("S-F5", false), b"\x1b[15;2~");
    }

    #[test]
    fn encodes_ctrl_and_meta_chords() {
        assert_eq!(encode_named_key("C-a", false), b"\x01");
        assert_eq!(encode_named_key("C-b", false), b"\x02");
        assert_eq!(encode_named_key("C-c", false), b"\x03");
        assert_eq!(encode_named_key("C-d", false), b"\x04");
        assert_eq!(encode_named_key("C-z", false), b"\x1a");
        assert_eq!(encode_named_key("C-[", false), b"\x1b");
        assert_eq!(encode_named_key("C-\\", false), b"\x1c");
        assert_eq!(encode_named_key("C-]", false), b"\x1d");
        assert_eq!(encode_named_key("C-Space", false), b"\x00");
        assert_eq!(encode_named_key("M-x", false), b"\x1bx");
        assert_eq!(encode_named_key("C-M-c", false), b"\x1b\x03");
        assert_eq!(encode_named_key("M-Enter", false), b"\x1b\r");
    }

    #[test]
    fn encodes_key_tokens_and_literal_fallback() {
        let seq = encode_key_tokens(
            &[
                KeyToken::Literal("1"),
                KeyToken::Named("Right"),
                KeyToken::Named("Enter"),
            ],
            true,
        );
        assert_eq!(seq, b"1\x1bOC\r");

        assert_eq!(encode_tmux_key_or_literal("Enter", true, false), b"Enter");
        assert_eq!(encode_tmux_key_or_literal("Enter", false, false), b"\r");
        assert_eq!(
            encode_tmux_key_or_literal("hello world", false, false),
            b"hello world"
        );
    }

    #[test]
    fn bracketed_paste_wraps_and_sanitizes_breakout() {
        assert_eq!(
            wrap_bracketed_paste(b"echo hi\n"),
            b"\x1b[200~echo hi\n\x1b[201~"
        );
        assert_eq!(
            wrap_bracketed_paste(b"safe\x1b[201~evil"),
            b"\x1b[200~safeevil\x1b[201~"
        );
        assert_eq!(encode_paste(b"abc", false), b"abc");
        assert_eq!(encode_paste(b"abc", true), b"\x1b[200~abc\x1b[201~");
    }

    #[test]
    fn bracketed_paste_strips_nested_breakout_sequences() {
        // Single-pass stripping leaves `\x1b[201~` intact for nested inputs like
        // `\x1b[\x1b[201~201~`; iterative tail truncation must collapse all levels.
        let nested = b"\x1b[\x1b[201~201~";
        assert_eq!(wrap_bracketed_paste(nested), b"\x1b[200~\x1b[201~");

        let triple_nested = b"pre\x1b[\x1b[\x1b[201~201~201~post";
        assert_eq!(
            wrap_bracketed_paste(triple_nested),
            b"\x1b[200~prepost\x1b[201~"
        );
    }
}
