//! `tm session input`, low-level raw input into a live session's PTY (the
//! terminal-lens write channel). Unlike `send`/`command`/`answer`, these are
//! NOT recorded as semantic messages — they're raw key events, the way a human
//! at the keyboard drives a TUI overlay (menus, pickers, filters, y/n prompts).
//!
//! - `input key`  — named keys & chords (`enter`, `esc`, `down`, `delete`,
//!   `ctrl-c`, `shift-tab`, …), one write per invocation, tokens concatenated.
//! - `input type` — literal text WITHOUT pressing Enter ("send without enter").
//!
//! Both resolve to a raw byte payload that travels the same control-socket
//! path the web/desktop terminal lens uses (`control::term_input`).

use anyhow::{Context, Result, bail};
use base64::Engine as _;

use crate::cli::InputRequest;
use crate::{control, session};

/// Long help for `input key`, documenting the key vocabulary.
pub const KEY_HELP: &str = "\
Send one or more keys/chords into a session's terminal, in order.

NAMED KEYS
  enter (return, cr)   esc (escape)        tab        backtab (shift-tab)
  space                backspace (bs)      delete (del)   insert (ins)
  up down left right   home  end           pageup (pgup)  pagedown (pgdn)
  f1 .. f12            a single character (e.g. y, n, /, 5)

CHORDS (combine with -)
  ctrl-c  ctrl-d  ctrl-u  ctrl-k  ctrl-w  ctrl-a  ctrl-e  ctrl-l  ctrl-r
  alt-enter  alt-backspace  alt-f  alt-b
  ctrl-left  shift-tab  ctrl-shift-home   (modifiers fold into the sequence)

EXAMPLES
  tm session input key latest down down enter     # pick the 3rd menu item
  tm session input key latest ctrl-c              # interrupt
  tm session input key latest delete              # forward-delete a char
  tm session input type latest \"gpt-5\"            # filter a picker, no submit";

pub fn run(request: InputRequest) -> Result<i32> {
    if request.bytes.is_empty() {
        bail!("nothing to send (empty input)");
    }
    let id = session::resolve_id(&request.session)
        .with_context(|| format!("resolve input target `{}`", request.session))?;
    crate::authorization::enforce_local(crate::authorization::Action::SessionControl, &id)?;
    let socket = match session::live_socket_path(&id) {
        Ok(socket) => socket,
        Err(_) => {
            let client = crate::commands::federated::DaemonClient::load_for_session(&id)?;
            let target = if crate::session_id::is_canonical(&id) {
                crate::commands::federated::ensure_session_machine_with_client(
                    &client,
                    &id,
                    request.machine.as_deref(),
                )?;
                id.clone()
            } else {
                let view = crate::commands::federated::get_session_view_with_client(
                    &client,
                    &id,
                    request.machine.as_deref(),
                )
                .with_context(|| format!("resolve input target `{id}` via the daemon"))?;
                // bind the write to the verified identity, even if the slug changes.
                let target = view
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .filter(|id| crate::session_id::is_canonical(id))
                    .context("daemon returned no canonical session id for input target")?;
                crate::authorization::enforce_local(
                    crate::authorization::Action::SessionControl,
                    target,
                )?;
                target.to_string()
            };
            let b64 = base64::engine::general_purpose::STANDARD.encode(&request.bytes);
            let path = crate::commands::federated::session_path(&target, "input");
            let _: serde_json::Value =
                client.post_json(&path, &serde_json::json!({ "bytes_b64": b64 }))?;
            return Ok(0);
        }
    };
    if request.machine.is_some() {
        crate::commands::federated::ensure_local_session_machine(&id, request.machine.as_deref())?;
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(&request.bytes);
    control::term_input(&socket, b64)
}

/// Parse a sequence of key tokens (`down`, `enter`, `ctrl-c`, `shift-tab`, …)
/// into the raw byte stream a terminal sends for them. Tokens concatenate.
pub fn parse_keys(tokens: &[String]) -> Result<Vec<u8>> {
    if tokens.is_empty() {
        bail!("`input key` needs at least one key (e.g. enter, down, ctrl-c)");
    }
    let mut out = Vec::new();
    for tok in tokens {
        out.extend(parse_key_token(tok).with_context(|| format!("key `{tok}`"))?);
    }
    Ok(out)
}

fn parse_key_token(token: &str) -> Result<Vec<u8>> {
    if token.is_empty() {
        bail!("empty key");
    }
    // a single character is always literal (covers `-`, `/`, `y`, `5`, `A`, …)
    if token.chars().count() == 1 {
        return Ok(token.as_bytes().to_vec());
    }

    let lower = token.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('-').collect();
    let (mut ctrl, mut alt, mut shift) = (false, false, false);
    let mut rest = parts.as_slice();
    while rest.len() > 1 {
        match rest[0] {
            "ctrl" | "control" => ctrl = true,
            "alt" | "meta" | "opt" | "option" => alt = true,
            "shift" => shift = true,
            "cmd" | "super" | "win" => {
                bail!(
                    "modifier `{}` can't be sent through a terminal; use ctrl/alt/shift",
                    rest[0]
                )
            }
            _ => break,
        }
        rest = &rest[1..];
    }
    let base = rest.join("-");
    encode_key(&base, ctrl, alt, shift)
}

enum CsiForm {
    /// Cursor/edit key identified by a final byte (`ESC [ A`, modified `ESC [ 1 ; m A`).
    Final(u8),
    /// F1-F4: SS3 unmodified (`ESC O P`), CSI when modified (`ESC [ 1 ; m P`).
    Ss3(u8),
    /// Tilde key (`ESC [ 3 ~`, modified `ESC [ 3 ; m ~`).
    Tilde(u8),
}

fn csi_form(name: &str) -> Option<CsiForm> {
    Some(match name {
        "up" => CsiForm::Final(b'A'),
        "down" => CsiForm::Final(b'B'),
        "right" => CsiForm::Final(b'C'),
        "left" => CsiForm::Final(b'D'),
        "home" => CsiForm::Final(b'H'),
        "end" => CsiForm::Final(b'F'),
        "insert" | "ins" => CsiForm::Tilde(2),
        "delete" | "del" => CsiForm::Tilde(3),
        "pageup" | "pgup" => CsiForm::Tilde(5),
        "pagedown" | "pgdn" | "pgdown" => CsiForm::Tilde(6),
        "f1" => CsiForm::Ss3(b'P'),
        "f2" => CsiForm::Ss3(b'Q'),
        "f3" => CsiForm::Ss3(b'R'),
        "f4" => CsiForm::Ss3(b'S'),
        "f5" => CsiForm::Tilde(15),
        "f6" => CsiForm::Tilde(17),
        "f7" => CsiForm::Tilde(18),
        "f8" => CsiForm::Tilde(19),
        "f9" => CsiForm::Tilde(20),
        "f10" => CsiForm::Tilde(21),
        "f11" => CsiForm::Tilde(23),
        "f12" => CsiForm::Tilde(24),
        _ => return None,
    })
}

/// xterm modifier code: 1 + shift(1) + alt(2) + ctrl(4).
fn mod_code(ctrl: bool, alt: bool, shift: bool) -> u8 {
    1 + (shift as u8) + ((alt as u8) << 1) + ((ctrl as u8) << 2)
}

fn csi_final(byte: u8, code: u8, ss3: bool) -> Vec<u8> {
    if code == 1 {
        if ss3 {
            vec![0x1b, b'O', byte]
        } else {
            vec![0x1b, b'[', byte]
        }
    } else {
        let mut v = vec![0x1b, b'[', b'1', b';'];
        v.extend(code.to_string().into_bytes());
        v.push(byte);
        v
    }
}

fn csi_tilde(n: u8, code: u8) -> Vec<u8> {
    let mut v = vec![0x1b, b'['];
    v.extend(n.to_string().into_bytes());
    if code != 1 {
        v.push(b';');
        v.extend(code.to_string().into_bytes());
    }
    v.push(b'~');
    v
}

fn encode_key(base: &str, ctrl: bool, alt: bool, shift: bool) -> Result<Vec<u8>> {
    // cursor / edit / function keys — modifiers fold into the escape sequence
    if let Some(form) = csi_form(base) {
        let code = mod_code(ctrl, alt, shift);
        return Ok(match form {
            CsiForm::Final(b) => csi_final(b, code, false),
            CsiForm::Ss3(b) => csi_final(b, code, true),
            CsiForm::Tilde(n) => csi_tilde(n, code),
        });
    }

    // shift-tab → backtab
    if base == "tab" && shift {
        return Ok(if alt {
            vec![0x1b, 0x1b, b'[', b'Z']
        } else {
            vec![0x1b, b'[', b'Z']
        });
    }

    let raw: Option<Vec<u8>> = match base {
        "enter" | "return" | "cr" => Some(vec![b'\r']),
        "tab" => Some(vec![b'\t']),
        "space" => Some(if ctrl { vec![0] } else { vec![b' '] }),
        "esc" | "escape" => Some(vec![0x1b]),
        "backspace" | "bs" => Some(vec![0x7f]),
        "backtab" => Some(vec![0x1b, b'[', b'Z']),
        _ => None,
    };

    let mut bytes = if let Some(b) = raw {
        b
    } else if base.chars().count() == 1 {
        let mut c = base.chars().next().unwrap();
        if shift {
            c = c.to_ascii_uppercase();
        }
        if ctrl {
            let lc = c.to_ascii_lowercase();
            if lc.is_ascii_alphabetic() {
                vec![(lc as u8) & 0x1f]
            } else {
                bail!("ctrl-{base} is not a known control key");
            }
        } else {
            let mut buf = [0u8; 4];
            c.encode_utf8(&mut buf).as_bytes().to_vec()
        }
    } else {
        bail!(
            "unknown key `{base}` — try enter, esc, tab, up/down/left/right, home, end, \
             pageup, pagedown, delete, backspace, space, insert, f1-f12, or a single character"
        );
    };

    // meta/alt prefixes with ESC for non-CSI keys
    if alt {
        bytes.insert(0, 0x1b);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(s: &[&str]) -> Vec<u8> {
        parse_keys(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn key_input_protocol() {
        for (input, expected) in [
            ("enter", &b"\r"[..]),
            ("esc", &b"\x1b"[..]),
            ("tab", &b"\t"[..]),
            ("space", &b" "[..]),
            ("backspace", &b"\x7f"[..]),
            ("y", &b"y"[..]),
            ("/", &b"/"[..]),
            ("up", &b"\x1b[A"[..]),
            ("down", &b"\x1b[B"[..]),
            ("delete", &b"\x1b[3~"[..]),
            ("pageup", &b"\x1b[5~"[..]),
            ("home", &b"\x1b[H"[..]),
            ("ctrl-c", &b"\x03"[..]),
            ("ctrl-u", &b"\x15"[..]),
            ("shift-tab", &b"\x1b[Z"[..]),
            ("backtab", &b"\x1b[Z"[..]),
            ("alt-enter", &b"\x1b\r"[..]),
            ("ctrl-left", &b"\x1b[1;5D"[..]),
            ("ctrl-delete", &b"\x1b[3;5~"[..]),
        ] {
            assert_eq!(keys(&[input]), expected, "{input}");
        }
        assert_eq!(keys(&["down", "down", "enter"]), b"\x1b[B\x1b[B\r");
        assert!(parse_keys(&["nope".to_string()]).is_err());
    }
}
