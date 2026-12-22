use std::io;

use crate::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, KeyboardEnhancementFlags,
    MediaKeyCode, ModifierKeyCode, MouseButton, MouseEvent, MouseEventKind,
};

use crate::event::internal::InternalEvent;
#[cfg(feature = "unknown-sequences")]
use crate::event::{Csi, Sequence};

// Event parsing
//
// This code (& previous one) are kind of ugly. We have to think about this,
// because it's really not maintainable, no tests, etc.
//
// Every fn returns Result<Option<InputEvent>>
//
// Ok(None) -> wait for more bytes
// Err(_) -> failed to parse event, clear the buffer
// Ok(Some(event)) -> we have event, clear the buffer
//

fn could_not_parse_event_error() -> io::Error {
    io::Error::other("Could not parse an event.")
}

/// After [`parse_event`] failed, drops the rejected sequence from the buffer but keeps the input
/// that cut it short, if any: a control character such as Enter or Ctrl-C, or the start of another
/// escape sequence. Returns whether anything is left to parse.
pub(crate) fn keep_interrupting_input(buffer: &mut Vec<u8>) -> bool {
    let start = match buffer[..] {
        [_, .., 0x00..=0x1F | 0x7F] => buffer.len() - 1,
        [_, .., b'\x1B', _] => buffer.len() - 2,
        _ => return false,
    };
    buffer.drain(..start);
    true
}

pub(crate) fn parse_event(
    buffer: &[u8],
    input_available: bool,
) -> io::Result<Option<InternalEvent>> {
    if buffer.is_empty() {
        return Ok(None);
    }

    match buffer[0] {
        b'\x1B' => {
            if buffer.len() == 1 {
                if input_available {
                    // Possible Esc sequence
                    Ok(None)
                } else {
                    Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Esc.into()))))
                }
            } else {
                match buffer[1] {
                    b'O' => {
                        if buffer.len() == 2 {
                            Ok(None)
                        } else {
                            match buffer[2] {
                                b'D' => {
                                    Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Left.into()))))
                                }
                                b'C' => Ok(Some(InternalEvent::Event(Event::Key(
                                    KeyCode::Right.into(),
                                )))),
                                b'A' => {
                                    Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Up.into()))))
                                }
                                b'B' => {
                                    Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Down.into()))))
                                }
                                b'H' => {
                                    Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Home.into()))))
                                }
                                b'F' => {
                                    Ok(Some(InternalEvent::Event(Event::Key(KeyCode::End.into()))))
                                }
                                // Keypad Enter in application keypad mode.
                                b'M' => Ok(Some(InternalEvent::Event(Event::Key(
                                    KeyEvent::from(KeyCode::Enter)
                                        .with_state(KeyEventState::KEYPAD),
                                )))),
                                // F1-F4
                                val @ b'P'..=b'S' => Ok(Some(InternalEvent::Event(Event::Key(
                                    KeyCode::F(1 + val - b'P').into(),
                                )))),
                                _ => Err(could_not_parse_event_error()),
                            }
                        }
                    }
                    b'[' => parse_csi(buffer),
                    // `ESC ]`, `ESC P` and `ESC _` are also Alt+], Alt+Shift+P and Alt+_, so
                    // they only start an OSC, DCS or APC when more follows in the same read: a
                    // parameter byte for OSC and DCS, any printable character for APC (kitty's
                    // graphics replies start `ESC _ G`).
                    #[cfg(feature = "unknown-sequences")]
                    b']' | b'P' | b'_' if buffer.len() == 2 && input_available => Ok(None),
                    #[cfg(feature = "unknown-sequences")]
                    b']' | b'P' if buffer.len() > 2 && matches!(buffer[2], 0x30..=0x3F) => {
                        parse_string_sequence(buffer)
                    }
                    #[cfg(feature = "unknown-sequences")]
                    b'_' if buffer.len() > 2 && matches!(buffer[2], 0x20..=0x7E) => {
                        parse_string_sequence(buffer)
                    }
                    b'\x1B' => Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Esc.into())))),
                    _ => parse_event(&buffer[1..], input_available).map(|event_option| {
                        event_option.map(|event| {
                            if let InternalEvent::Event(Event::Key(key_event)) = event {
                                let mut alt_key_event = key_event;
                                alt_key_event.modifiers |= KeyModifiers::ALT;
                                InternalEvent::Event(Event::Key(alt_key_event))
                            } else {
                                event
                            }
                        })
                    }),
                }
            }
        }
        b'\r' => Ok(Some(InternalEvent::Event(Event::Key(
            KeyCode::Enter.into(),
        )))),
        // Issue #371: \n = 0xA, which is also the keycode for Ctrl+J. The only reason we get
        // newlines as input is because the terminal converts \r into \n for us. When we
        // enter raw mode, we disable that, so \n no longer has any meaning - it's better to
        // use Ctrl+J. Waiting to handle it here means it gets picked up later
        b'\n' if !crate::terminal::sys::is_raw_mode_enabled() => Ok(Some(InternalEvent::Event(
            Event::Key(KeyCode::Enter.into()),
        ))),
        b'\t' => Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Tab.into())))),
        b'\x7F' => Ok(Some(InternalEvent::Event(Event::Key(
            KeyCode::Backspace.into(),
        )))),
        c @ b'\x01'..=b'\x1A' => Ok(Some(InternalEvent::Event(Event::Key(KeyEvent::new(
            KeyCode::Char((c - 0x1 + b'a') as char),
            KeyModifiers::CONTROL,
        ))))),
        c @ b'\x1C'..=b'\x1F' => Ok(Some(InternalEvent::Event(Event::Key(KeyEvent::new(
            KeyCode::Char((c - 0x1C + b'\\') as char),
            KeyModifiers::CONTROL,
        ))))),
        b'\0' => Ok(Some(InternalEvent::Event(Event::Key(KeyEvent::new(
            KeyCode::Char(' '),
            KeyModifiers::CONTROL,
        ))))),
        _ => parse_utf8_char(buffer).map(|maybe_char| {
            maybe_char
                .map(KeyCode::Char)
                .map(char_code_to_event)
                .map(Event::Key)
                .map(InternalEvent::Event)
        }),
    }
}

// converts KeyCode to KeyEvent (adds shift modifier in case of uppercase characters)
fn char_code_to_event(code: KeyCode) -> KeyEvent {
    let modifiers = match code {
        KeyCode::Char(c) if c.is_uppercase() => KeyModifiers::SHIFT,
        _ => KeyModifiers::empty(),
    };
    KeyEvent::new(code, modifiers)
}

pub(crate) fn parse_csi(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    assert!(buffer.starts_with(b"\x1B[")); // ESC [

    if buffer.len() == 2 {
        return Ok(None);
    }

    // Sequences that don't follow the ECMA-48 shape, so they're handled before it.
    match buffer[2] {
        b'[' => {
            return if buffer.len() == 3 {
                Ok(None)
            } else {
                match buffer[3] {
                    // NOTE (@imdaveho): cannot find when this occurs;
                    // having another '[' after ESC[ not a likely scenario
                    val @ b'A'..=b'E' => Ok(Some(InternalEvent::Event(Event::Key(
                        KeyCode::F(1 + val - b'A').into(),
                    )))),
                    _ => Err(could_not_parse_event_error()),
                }
            };
        }
        // X10 mouse: three raw bytes follow the `M`, and they aren't CSI bytes.
        b'M' => return parse_csi_normal_mouse(buffer),
        _ => {}
    }

    #[cfg(feature = "bracketed-paste")]
    if buffer.starts_with(b"\x1B[200~") {
        return parse_csi_bracketed_paste(buffer);
    }

    // ESC [ parameters intermediates final
    let Some((params_end, final_index)) = csi_extent(buffer)? else {
        return Ok(None);
    };

    match parse_known_csi(buffer, params_end, final_index) {
        Ok(Some(event)) => Ok(Some(event)),
        // A complete sequence that we have no parser for, or that our parser rejected. Waiting
        // for more bytes here would wedge the reader and swallow later input (#1104).
        #[cfg(feature = "unknown-sequences")]
        _ => Ok(Some(unknown_csi(buffer, params_end, final_index))),
        #[cfg(not(feature = "unknown-sequences"))]
        _ => Err(could_not_parse_event_error()),
    }
}

/// Finds where a CSI sequence's parameters end and where its final byte is, following ECMA-48:
/// parameter bytes 0x30–0x3F, then intermediate bytes 0x20–0x2F, then one final byte 0x40–0x7E.
///
/// Returns `Ok(None)` if the final byte hasn't arrived yet, and an error if a byte can't be part
/// of a CSI sequence at all.
fn csi_extent(buffer: &[u8]) -> io::Result<Option<(usize, usize)>> {
    let mut i = 2;
    while i < buffer.len() && matches!(buffer[i], 0x30..=0x3F) {
        i += 1;
    }
    let params_end = i;
    while i < buffer.len() && matches!(buffer[i], 0x20..=0x2F) {
        i += 1;
    }
    match buffer.get(i) {
        None => Ok(None),
        Some(0x40..=0x7E) if i == buffer.len() - 1 => Ok(Some((params_end, i))),
        _ => Err(could_not_parse_event_error()),
    }
}

/// Parses the CSI sequences crossterm has events for. `buffer` holds one complete sequence.
fn parse_known_csi(
    buffer: &[u8],
    params_end: usize,
    final_index: usize,
) -> io::Result<Option<InternalEvent>> {
    if params_end != final_index {
        // None of the sequences we parse have intermediate bytes.
        return Ok(None);
    }
    let final_byte = buffer[final_index];

    let input_event = match buffer[2] {
        // No parameters: the final byte follows ESC [ directly.
        _ if params_end == 2 => match final_byte {
            b'D' => Event::Key(KeyCode::Left.into()),
            b'C' => Event::Key(KeyCode::Right.into()),
            b'A' => Event::Key(KeyCode::Up.into()),
            b'B' => Event::Key(KeyCode::Down.into()),
            b'H' => Event::Key(KeyCode::Home.into()),
            b'F' => Event::Key(KeyCode::End.into()),
            b'Z' => Event::Key(KeyEvent::new_with_kind(
                KeyCode::BackTab,
                KeyModifiers::SHIFT,
                KeyEventKind::Press,
            )),
            b'I' => Event::FocusGained,
            b'O' => Event::FocusLost,
            // P, Q, and S for compatibility with Kitty keyboard protocol,
            // as the 1 in 'CSI 1 P' etc. must be omitted if there are no
            // modifiers pressed:
            // https://sw.kovidgoyal.net/kitty/keyboard-protocol/#legacy-functional-keys
            b'P' => Event::Key(KeyCode::F(1).into()),
            b'Q' => Event::Key(KeyCode::F(2).into()),
            b'S' => Event::Key(KeyCode::F(4).into()),
            _ => return Ok(None),
        },
        b'<' => match final_byte {
            b'M' | b'm' => return parse_csi_sgr_mouse(buffer),
            _ => return Ok(None),
        },
        b'?' => match final_byte {
            b'u' => return parse_csi_keyboard_enhancement_flags(buffer),
            b'c' => return parse_csi_primary_device_attributes(buffer),
            _ => return Ok(None),
        },
        b';' => return parse_csi_modifier_key_code(buffer),
        b'0'..=b'9' => match final_byte {
            b'M' => return parse_csi_rxvt_mouse(buffer),
            b'~' => return parse_csi_special_key_code(buffer),
            b'u' => return parse_csi_u_encoded_key_code(buffer),
            b'R' => return parse_csi_cursor_position(buffer),
            _ => return parse_csi_modifier_key_code(buffer),
        },
        // `>`, `=` and `:` start sequences that crossterm has no events for, such as XTVERSION
        // and the Secondary Device Attributes reply.
        _ => return Ok(None),
    };

    Ok(Some(InternalEvent::Event(input_event)))
}

#[cfg(feature = "unknown-sequences")]
fn unknown_csi(buffer: &[u8], params_end: usize, final_index: usize) -> InternalEvent {
    // csi_extent only accepts ASCII, so these conversions can't fail.
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    InternalEvent::Event(Event::Sequence(Sequence::Csi(Csi::new(
        text(&buffer[2..params_end]),
        text(&buffer[params_end..final_index]),
        buffer[final_index] as char,
    ))))
}

/// The longest OSC, DCS or APC sequence the parser collects before giving up on it.
#[cfg(feature = "unknown-sequences")]
const MAX_STRING_SEQUENCE_LEN: usize = 1024 * 1024;

/// Parses an OSC (`ESC ] … ST`), DCS (`ESC P … ST`) or APC (`ESC _ … ST`) sequence. ST is
/// `ESC \`, and an OSC may also end with BEL.
#[cfg(feature = "unknown-sequences")]
fn parse_string_sequence(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    assert!(matches!(buffer, [b'\x1B', b']' | b'P' | b'_', ..]));

    let len = buffer.len();
    let last = buffer[len - 1];
    let after_esc = len > 3 && buffer[len - 2] == b'\x1B';

    let data = match last {
        b'\\' if after_esc => &buffer[2..len - 2],
        // ESC followed by anything but `\` cancels the sequence.
        _ if after_esc => return Err(could_not_parse_event_error()),
        0x07 if buffer[1] == b']' => &buffer[2..len - 1],
        0x1B => return Ok(None),
        // Terminal replies never contain other C0 controls, so this is a user who typed Alt+] and
        // then a digit, say. The reader goes on to parse the control character as a key.
        0x00..=0x1F | 0x7F => return Err(could_not_parse_event_error()),
        _ if len > MAX_STRING_SEQUENCE_LEN => return Err(could_not_parse_event_error()),
        _ => return Ok(None),
    };

    let sequence = match buffer[1] {
        b']' => Sequence::Osc(data.to_vec()),
        b'P' => Sequence::Dcs(data.to_vec()),
        _ => Sequence::Apc(data.to_vec()),
    };
    Ok(Some(InternalEvent::Event(Event::Sequence(sequence))))
}

pub(crate) fn next_parsed<T>(iter: &mut dyn Iterator<Item = &str>) -> io::Result<T>
where
    T: std::str::FromStr,
{
    iter.next()
        .ok_or_else(could_not_parse_event_error)?
        .parse::<T>()
        .map_err(|_| could_not_parse_event_error())
}

fn modifier_and_kind_parsed(iter: &mut dyn Iterator<Item = &str>) -> io::Result<(u8, u8)> {
    let mut sub_split = iter
        .next()
        .ok_or_else(could_not_parse_event_error)?
        .split(':');

    let modifier_mask = next_parsed::<u8>(&mut sub_split)?;

    if let Ok(kind_code) = next_parsed::<u8>(&mut sub_split) {
        Ok((modifier_mask, kind_code))
    } else {
        Ok((modifier_mask, 1))
    }
}

pub(crate) fn parse_csi_cursor_position(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // ESC [ Cy ; Cx R
    //   Cy - cursor row number (starting from 1)
    //   Cx - cursor column number (starting from 1)
    assert!(buffer.starts_with(b"\x1B[")); // ESC [
    assert!(buffer.ends_with(b"R"));

    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;

    let mut split = s.split(';');

    let y = next_parsed::<u16>(&mut split)?.saturating_sub(1);
    let x = next_parsed::<u16>(&mut split)?.saturating_sub(1);

    Ok(Some(InternalEvent::CursorPosition(x, y)))
}

fn parse_csi_keyboard_enhancement_flags(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // ESC [ ? flags u
    assert!(buffer.starts_with(b"\x1B[?")); // ESC [ ?
    assert!(buffer.ends_with(b"u"));

    let s = std::str::from_utf8(&buffer[3..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;
    let bits = next_parsed::<u32>(&mut s.split(';'))?;

    // Drops flags crossterm doesn't support yet, such as 16 (report associated text).
    let flags = KeyboardEnhancementFlags::from_bits_truncate(bits as u8);

    Ok(Some(InternalEvent::KeyboardEnhancementFlags(flags)))
}

fn parse_csi_primary_device_attributes(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // ESC [ 64 ; attr1 ; attr2 ; ... ; attrn ; c
    assert!(buffer.starts_with(b"\x1B[?"));
    assert!(buffer.ends_with(b"c"));

    // This is a stub for parsing the primary device attributes. This response is not
    // exposed in the crossterm API so we don't need to parse the individual attributes yet.
    // See <https://vt100.net/docs/vt510-rm/DA1.html>

    Ok(Some(InternalEvent::PrimaryDeviceAttributes))
}

fn parse_modifiers(mask: u8) -> KeyModifiers {
    let modifier_mask = mask.saturating_sub(1);
    let mut modifiers = KeyModifiers::empty();
    if modifier_mask & 1 != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if modifier_mask & 2 != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if modifier_mask & 4 != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    if modifier_mask & 8 != 0 {
        modifiers |= KeyModifiers::SUPER;
    }
    if modifier_mask & 16 != 0 {
        modifiers |= KeyModifiers::HYPER;
    }
    if modifier_mask & 32 != 0 {
        modifiers |= KeyModifiers::META;
    }
    modifiers
}

fn parse_modifiers_to_state(mask: u8) -> KeyEventState {
    let modifier_mask = mask.saturating_sub(1);
    let mut state = KeyEventState::empty();
    if modifier_mask & 64 != 0 {
        state |= KeyEventState::CAPS_LOCK;
    }
    if modifier_mask & 128 != 0 {
        state |= KeyEventState::NUM_LOCK;
    }
    state
}

fn parse_key_event_kind(kind: u8) -> KeyEventKind {
    match kind {
        1 => KeyEventKind::Press,
        2 => KeyEventKind::Repeat,
        3 => KeyEventKind::Release,
        _ => KeyEventKind::Press,
    }
}

pub(crate) fn parse_csi_modifier_key_code(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    assert!(buffer.starts_with(b"\x1B[")); // ESC [
    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;
    let mut split = s.split(';');

    split.next();

    let (modifiers, kind) =
        if let Ok((modifier_mask, kind_code)) = modifier_and_kind_parsed(&mut split) {
            (
                parse_modifiers(modifier_mask),
                parse_key_event_kind(kind_code),
            )
        } else if buffer.len() > 3 {
            (
                parse_modifiers(
                    (buffer[buffer.len() - 2] as char)
                        .to_digit(10)
                        .ok_or_else(could_not_parse_event_error)? as u8,
                ),
                KeyEventKind::Press,
            )
        } else {
            (KeyModifiers::NONE, KeyEventKind::Press)
        };
    let key = buffer[buffer.len() - 1];

    let keycode = match key {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'F' => KeyCode::End,
        b'H' => KeyCode::Home,
        b'P' => KeyCode::F(1),
        b'Q' => KeyCode::F(2),
        b'R' => KeyCode::F(3),
        b'S' => KeyCode::F(4),
        _ => return Err(could_not_parse_event_error()),
    };

    let input_event = Event::Key(KeyEvent::new_with_kind(keycode, modifiers, kind));

    Ok(Some(InternalEvent::Event(input_event)))
}

fn translate_functional_key_code(codepoint: u32) -> Option<(KeyCode, KeyEventState)> {
    if let Some(keycode) = match codepoint {
        57399 => Some(KeyCode::Char('0')),
        57400 => Some(KeyCode::Char('1')),
        57401 => Some(KeyCode::Char('2')),
        57402 => Some(KeyCode::Char('3')),
        57403 => Some(KeyCode::Char('4')),
        57404 => Some(KeyCode::Char('5')),
        57405 => Some(KeyCode::Char('6')),
        57406 => Some(KeyCode::Char('7')),
        57407 => Some(KeyCode::Char('8')),
        57408 => Some(KeyCode::Char('9')),
        57409 => Some(KeyCode::Char('.')),
        57410 => Some(KeyCode::Char('/')),
        57411 => Some(KeyCode::Char('*')),
        57412 => Some(KeyCode::Char('-')),
        57413 => Some(KeyCode::Char('+')),
        57414 => Some(KeyCode::Enter),
        57415 => Some(KeyCode::Char('=')),
        57416 => Some(KeyCode::Char(',')),
        57417 => Some(KeyCode::Left),
        57418 => Some(KeyCode::Right),
        57419 => Some(KeyCode::Up),
        57420 => Some(KeyCode::Down),
        57421 => Some(KeyCode::PageUp),
        57422 => Some(KeyCode::PageDown),
        57423 => Some(KeyCode::Home),
        57424 => Some(KeyCode::End),
        57425 => Some(KeyCode::Insert),
        57426 => Some(KeyCode::Delete),
        57427 => Some(KeyCode::KeypadBegin),
        _ => None,
    } {
        return Some((keycode, KeyEventState::KEYPAD));
    }

    if let Some(keycode) = match codepoint {
        57358 => Some(KeyCode::CapsLock),
        57359 => Some(KeyCode::ScrollLock),
        57360 => Some(KeyCode::NumLock),
        57361 => Some(KeyCode::PrintScreen),
        57362 => Some(KeyCode::Pause),
        57363 => Some(KeyCode::Menu),
        57376 => Some(KeyCode::F(13)),
        57377 => Some(KeyCode::F(14)),
        57378 => Some(KeyCode::F(15)),
        57379 => Some(KeyCode::F(16)),
        57380 => Some(KeyCode::F(17)),
        57381 => Some(KeyCode::F(18)),
        57382 => Some(KeyCode::F(19)),
        57383 => Some(KeyCode::F(20)),
        57384 => Some(KeyCode::F(21)),
        57385 => Some(KeyCode::F(22)),
        57386 => Some(KeyCode::F(23)),
        57387 => Some(KeyCode::F(24)),
        57388 => Some(KeyCode::F(25)),
        57389 => Some(KeyCode::F(26)),
        57390 => Some(KeyCode::F(27)),
        57391 => Some(KeyCode::F(28)),
        57392 => Some(KeyCode::F(29)),
        57393 => Some(KeyCode::F(30)),
        57394 => Some(KeyCode::F(31)),
        57395 => Some(KeyCode::F(32)),
        57396 => Some(KeyCode::F(33)),
        57397 => Some(KeyCode::F(34)),
        57398 => Some(KeyCode::F(35)),
        57428 => Some(KeyCode::Media(MediaKeyCode::Play)),
        57429 => Some(KeyCode::Media(MediaKeyCode::Pause)),
        57430 => Some(KeyCode::Media(MediaKeyCode::PlayPause)),
        57431 => Some(KeyCode::Media(MediaKeyCode::Reverse)),
        57432 => Some(KeyCode::Media(MediaKeyCode::Stop)),
        57433 => Some(KeyCode::Media(MediaKeyCode::FastForward)),
        57434 => Some(KeyCode::Media(MediaKeyCode::Rewind)),
        57435 => Some(KeyCode::Media(MediaKeyCode::TrackNext)),
        57436 => Some(KeyCode::Media(MediaKeyCode::TrackPrevious)),
        57437 => Some(KeyCode::Media(MediaKeyCode::Record)),
        57438 => Some(KeyCode::Media(MediaKeyCode::LowerVolume)),
        57439 => Some(KeyCode::Media(MediaKeyCode::RaiseVolume)),
        57440 => Some(KeyCode::Media(MediaKeyCode::MuteVolume)),
        57441 => Some(KeyCode::Modifier(ModifierKeyCode::LeftShift)),
        57442 => Some(KeyCode::Modifier(ModifierKeyCode::LeftControl)),
        57443 => Some(KeyCode::Modifier(ModifierKeyCode::LeftAlt)),
        57444 => Some(KeyCode::Modifier(ModifierKeyCode::LeftSuper)),
        57445 => Some(KeyCode::Modifier(ModifierKeyCode::LeftHyper)),
        57446 => Some(KeyCode::Modifier(ModifierKeyCode::LeftMeta)),
        57447 => Some(KeyCode::Modifier(ModifierKeyCode::RightShift)),
        57448 => Some(KeyCode::Modifier(ModifierKeyCode::RightControl)),
        57449 => Some(KeyCode::Modifier(ModifierKeyCode::RightAlt)),
        57450 => Some(KeyCode::Modifier(ModifierKeyCode::RightSuper)),
        57451 => Some(KeyCode::Modifier(ModifierKeyCode::RightHyper)),
        57452 => Some(KeyCode::Modifier(ModifierKeyCode::RightMeta)),
        57453 => Some(KeyCode::Modifier(ModifierKeyCode::IsoLevel3Shift)),
        57454 => Some(KeyCode::Modifier(ModifierKeyCode::IsoLevel5Shift)),
        _ => None,
    } {
        return Some((keycode, KeyEventState::empty()));
    }

    None
}

pub(crate) fn parse_csi_u_encoded_key_code(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    assert!(buffer.starts_with(b"\x1B[")); // ESC [
    assert!(buffer.ends_with(b"u"));

    // This function parses `CSI … u` sequences. These are sequences defined in either
    // the `CSI u` (a.k.a. "Fix Keyboard Input on Terminals - Please", https://www.leonerd.org.uk/hacks/fixterms/)
    // or Kitty Keyboard Protocol (https://sw.kovidgoyal.net/kitty/keyboard-protocol/) specifications.
    // This CSI sequence is a tuple of semicolon-separated numbers.
    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;
    let mut split = s.split(';');

    // In `CSI u`, this is parsed as:
    //
    //     CSI codepoint ; modifiers u
    //     codepoint: ASCII Dec value
    //
    // The Kitty Keyboard Protocol extends this with optional components that can be
    // enabled progressively. The full sequence is parsed as:
    //
    //     CSI unicode-key-code:alternate-key-codes ; modifiers:event-type ; text-as-codepoints u
    let mut codepoints = split
        .next()
        .ok_or_else(could_not_parse_event_error)?
        .split(':');

    let codepoint = codepoints
        .next()
        .ok_or_else(could_not_parse_event_error)?
        .parse::<u32>()
        .map_err(|_| could_not_parse_event_error())?;

    let (mut modifiers, kind, state_from_modifiers) =
        if let Ok((modifier_mask, kind_code)) = modifier_and_kind_parsed(&mut split) {
            (
                parse_modifiers(modifier_mask),
                parse_key_event_kind(kind_code),
                parse_modifiers_to_state(modifier_mask),
            )
        } else {
            (KeyModifiers::NONE, KeyEventKind::Press, KeyEventState::NONE)
        };

    let (mut keycode, state_from_keycode) = {
        if let Some((special_key_code, state)) = translate_functional_key_code(codepoint) {
            (special_key_code, state)
        } else if let Some(c) = char::from_u32(codepoint) {
            (
                match c {
                    '\x1B' => KeyCode::Esc,
                    '\r' => KeyCode::Enter,
                    // Issue #371: \n = 0xA, which is also the keycode for Ctrl+J. The only reason
                    // we get newlines as input is because the terminal converts
                    // \r into \n for us. When we enter raw mode, we disable
                    // that, so \n no longer has any meaning - it's better to
                    // use Ctrl+J. Waiting to handle it here means it gets picked up later
                    '\n' if !crate::terminal::sys::is_raw_mode_enabled() => KeyCode::Enter,
                    '\t' => {
                        if modifiers.contains(KeyModifiers::SHIFT) {
                            KeyCode::BackTab
                        } else {
                            KeyCode::Tab
                        }
                    }
                    '\x7F' => KeyCode::Backspace,
                    _ => KeyCode::Char(c),
                },
                KeyEventState::empty(),
            )
        } else {
            return Err(could_not_parse_event_error());
        }
    };

    if let KeyCode::Modifier(modifier_keycode) = keycode {
        match modifier_keycode {
            ModifierKeyCode::LeftAlt | ModifierKeyCode::RightAlt => {
                modifiers.set(KeyModifiers::ALT, true)
            }
            ModifierKeyCode::LeftControl | ModifierKeyCode::RightControl => {
                modifiers.set(KeyModifiers::CONTROL, true)
            }
            ModifierKeyCode::LeftShift | ModifierKeyCode::RightShift => {
                modifiers.set(KeyModifiers::SHIFT, true)
            }
            ModifierKeyCode::LeftSuper | ModifierKeyCode::RightSuper => {
                modifiers.set(KeyModifiers::SUPER, true)
            }
            ModifierKeyCode::LeftHyper | ModifierKeyCode::RightHyper => {
                modifiers.set(KeyModifiers::HYPER, true)
            }
            ModifierKeyCode::LeftMeta | ModifierKeyCode::RightMeta => {
                modifiers.set(KeyModifiers::META, true)
            }
            _ => {}
        }
    }

    // When the "report alternate keys" flag is enabled in the Kitty Keyboard Protocol
    // and the terminal sends a keyboard event containing shift, the sequence will
    // contain an additional codepoint separated by a ':' character which contains
    // the shifted character according to the keyboard layout.
    if modifiers.contains(KeyModifiers::SHIFT) {
        if let Some(shifted_c) = codepoints
            .next()
            .and_then(|codepoint| codepoint.parse::<u32>().ok())
            .and_then(char::from_u32)
        {
            keycode = KeyCode::Char(shifted_c);
            modifiers.set(KeyModifiers::SHIFT, false);
        }
    }

    let input_event = Event::Key(KeyEvent::new_with_kind_and_state(
        keycode,
        modifiers,
        kind,
        state_from_keycode | state_from_modifiers,
    ));

    Ok(Some(InternalEvent::Event(input_event)))
}

/// First parameter of xterm's modifyOtherKeys form, `CSI 27 ; modifiers ; codepoint ~`.
///
/// This is a fixed marker, not a key code. The key is in the third parameter.
const MODIFY_OTHER_KEYS: u8 = 27;

pub(crate) fn parse_csi_special_key_code(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    assert!(buffer.starts_with(b"\x1B[")); // ESC [
    assert!(buffer.ends_with(b"~"));

    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;
    let mut split = s.split(';');

    // The first code identifies the key. A terminal can add alternate codes after it, separated by
    // colons: with "report alternate keys" on, iTerm2 sends `CSI 11:0;2~` for Shift+F1.
    let mut key_codes = split
        .next()
        .ok_or_else(could_not_parse_event_error)?
        .split(':');
    let first = next_parsed::<u8>(&mut key_codes)?;

    // This carries the same key as the `CSI codepoint ; modifiers u` form, so it is parsed as that
    // form.
    if first == MODIFY_OTHER_KEYS {
        let modifier_mask = next_parsed::<u8>(&mut split)?;
        let codepoint = next_parsed::<u32>(&mut split)?;
        if split.next().is_some() {
            return Err(could_not_parse_event_error());
        }
        return parse_csi_u_encoded_key_code(
            format!("\x1B[{codepoint};{modifier_mask}u").as_bytes(),
        );
    }

    let (modifiers, kind, state) =
        if let Ok((modifier_mask, kind_code)) = modifier_and_kind_parsed(&mut split) {
            (
                parse_modifiers(modifier_mask),
                parse_key_event_kind(kind_code),
                parse_modifiers_to_state(modifier_mask),
            )
        } else {
            (KeyModifiers::NONE, KeyEventKind::Press, KeyEventState::NONE)
        };

    let keycode = match first {
        1 | 7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        4 | 8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        // The numbers for F1 to F20 skip 16, 22, 27 and 30.
        // https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-VT220-Style-Function-Keys
        v @ 11..=15 => KeyCode::F(v - 10),
        v @ 17..=21 => KeyCode::F(v - 11),
        v @ 23..=26 => KeyCode::F(v - 12),
        v @ 28..=29 => KeyCode::F(v - 13),
        v @ 31..=34 => KeyCode::F(v - 14),
        _ => return Err(could_not_parse_event_error()),
    };

    let input_event = Event::Key(KeyEvent::new_with_kind_and_state(
        keycode, modifiers, kind, state,
    ));

    Ok(Some(InternalEvent::Event(input_event)))
}

pub(crate) fn parse_csi_rxvt_mouse(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // rxvt mouse encoding:
    // ESC [ Cb ; Cx ; Cy ; M

    assert!(buffer.starts_with(b"\x1B[")); // ESC [
    assert!(buffer.ends_with(b"M"));

    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;
    let mut split = s.split(';');

    let cb = next_parsed::<u8>(&mut split)?
        .checked_sub(32)
        .ok_or_else(could_not_parse_event_error)?;
    let (kind, modifiers) = parse_cb(cb)?;

    let cx = next_parsed::<u16>(&mut split)?.saturating_sub(1);
    let cy = next_parsed::<u16>(&mut split)?.saturating_sub(1);

    Ok(Some(InternalEvent::Event(Event::Mouse(MouseEvent {
        kind,
        column: cx,
        row: cy,
        modifiers,
    }))))
}

pub(crate) fn parse_csi_normal_mouse(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // Normal mouse encoding: ESC [ M CB Cx Cy (6 characters only).

    assert!(buffer.starts_with(b"\x1B[M")); // ESC [ M

    if buffer.len() < 6 {
        return Ok(None);
    }

    let cb = buffer[3]
        .checked_sub(32)
        .ok_or_else(could_not_parse_event_error)?;
    let (kind, modifiers) = parse_cb(cb)?;

    // See http://www.xfree86.org/current/ctlseqs.html#Mouse%20Tracking
    // The upper left character position on the terminal is denoted as 1,1.
    // Subtract 1 to keep it synced with cursor. Folded with the +32 protocol
    // offset into a single saturating op so coord byte 32 (1-indexed origin)
    // clamps to 0 rather than underflowing.
    let cx = u16::from(buffer[4].saturating_sub(33));
    let cy = u16::from(buffer[5].saturating_sub(33));

    Ok(Some(InternalEvent::Event(Event::Mouse(MouseEvent {
        kind,
        column: cx,
        row: cy,
        modifiers,
    }))))
}

pub(crate) fn parse_csi_sgr_mouse(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // ESC [ < Cb ; Cx ; Cy (;) (M or m)

    assert!(buffer.starts_with(b"\x1B[<")); // ESC [ <

    if !buffer.ends_with(b"m") && !buffer.ends_with(b"M") {
        return Ok(None);
    }

    let s = std::str::from_utf8(&buffer[3..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;
    let mut split = s.split(';');

    let cb = next_parsed::<u8>(&mut split)?;
    let (kind, modifiers) = parse_cb(cb)?;

    // See http://www.xfree86.org/current/ctlseqs.html#Mouse%20Tracking
    // The upper left character position on the terminal is denoted as 1,1.
    // Subtract 1 to keep it synced with cursor
    let cx = next_parsed::<u16>(&mut split)?.saturating_sub(1);
    let cy = next_parsed::<u16>(&mut split)?.saturating_sub(1);

    // When button 3 in Cb is used to represent mouse release, you can't tell which button was
    // released. SGR mode solves this by having the sequence end with a lowercase m if it's a
    // button release and an uppercase M if it's a button press.
    //
    // We've already checked that the last character is a lowercase or uppercase M at the start of
    // this function, so we just need one if.
    let kind = if buffer.last() == Some(&b'm') {
        match kind {
            MouseEventKind::Down(button) => MouseEventKind::Up(button),
            other => other,
        }
    } else {
        kind
    };

    Ok(Some(InternalEvent::Event(Event::Mouse(MouseEvent {
        kind,
        column: cx,
        row: cy,
        modifiers,
    }))))
}

/// Cb is the byte of a mouse input that contains the button being used, the key modifiers being
/// held and whether the mouse is dragging or not.
///
/// Bit layout of cb, from low to high:
///
/// - button number
/// - button number
/// - shift
/// - meta (alt)
/// - control
/// - mouse is dragging
/// - button number
/// - button number
fn parse_cb(cb: u8) -> io::Result<(MouseEventKind, KeyModifiers)> {
    let button_number = (cb & 0b0000_0011) | ((cb & 0b1100_0000) >> 4);
    let dragging = cb & 0b0010_0000 == 0b0010_0000;

    let kind = match (button_number, dragging) {
        (0, false) => MouseEventKind::Down(MouseButton::Left),
        (1, false) => MouseEventKind::Down(MouseButton::Middle),
        (2, false) => MouseEventKind::Down(MouseButton::Right),
        (0, true) => MouseEventKind::Drag(MouseButton::Left),
        (1, true) => MouseEventKind::Drag(MouseButton::Middle),
        (2, true) => MouseEventKind::Drag(MouseButton::Right),
        (3, false) => MouseEventKind::Up(MouseButton::Left),
        (3, true) | (4, true) | (5, true) => MouseEventKind::Moved,
        (4, false) => MouseEventKind::ScrollUp,
        (5, false) => MouseEventKind::ScrollDown,
        (6, false) => MouseEventKind::ScrollLeft,
        (7, false) => MouseEventKind::ScrollRight,
        // We do not support other buttons.
        _ => return Err(could_not_parse_event_error()),
    };

    let mut modifiers = KeyModifiers::empty();

    if cb & 0b0000_0100 == 0b0000_0100 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if cb & 0b0000_1000 == 0b0000_1000 {
        modifiers |= KeyModifiers::ALT;
    }
    if cb & 0b0001_0000 == 0b0001_0000 {
        modifiers |= KeyModifiers::CONTROL;
    }

    Ok((kind, modifiers))
}

#[cfg(feature = "bracketed-paste")]
pub(crate) fn parse_csi_bracketed_paste(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // ESC [ 2 0 0 ~ pasted text ESC 2 0 1 ~
    assert!(buffer.starts_with(b"\x1B[200~"));

    if !buffer.ends_with(b"\x1b[201~") {
        Ok(None)
    } else {
        let paste = String::from_utf8_lossy(&buffer[6..buffer.len() - 6]).to_string();
        Ok(Some(InternalEvent::Event(Event::Paste(paste))))
    }
}

pub(crate) fn parse_utf8_char(buffer: &[u8]) -> io::Result<Option<char>> {
    match std::str::from_utf8(buffer) {
        Ok(s) => {
            let ch = s.chars().next().ok_or_else(could_not_parse_event_error)?;

            Ok(Some(ch))
        }
        Err(_) => {
            // from_utf8 failed, but we have to check if we need more bytes for code point
            // and if all the bytes we have no are valid

            let required_bytes = match buffer[0] {
                // https://en.wikipedia.org/wiki/UTF-8#Description
                (0x00..=0x7F) => 1, // 0xxxxxxx
                (0xC0..=0xDF) => 2, // 110xxxxx 10xxxxxx
                (0xE0..=0xEF) => 3, // 1110xxxx 10xxxxxx 10xxxxxx
                (0xF0..=0xF7) => 4, // 11110xxx 10xxxxxx 10xxxxxx 10xxxxxx
                (0x80..=0xBF) | (0xF8..=0xFF) => return Err(could_not_parse_event_error()),
            };

            // More than 1 byte, check them for 10xxxxxx pattern
            if required_bytes > 1 && buffer.len() > 1 {
                for byte in &buffer[1..] {
                    if byte & !0b0011_1111 != 0b1000_0000 {
                        return Err(could_not_parse_event_error());
                    }
                }
            }

            if buffer.len() < required_bytes {
                // All bytes looks good so far, but we need more of them
                Ok(None)
            } else {
                Err(could_not_parse_event_error())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use crate::event::{KeyEventState, KeyModifiers, MouseButton, MouseEvent};

    use super::*;

    #[test]
    fn test_esc_key() {
        assert_eq!(
            parse_event(b"\x1B", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Esc.into()))),
        );
    }

    #[test]
    fn test_possible_esc_sequence() {
        assert_eq!(parse_event(b"\x1B", true).unwrap(), None,);
    }

    #[test]
    fn test_alt_key() {
        assert_eq!(
            parse_event(b"\x1Bc", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::ALT
            )))),
        );
    }

    #[test]
    fn test_alt_shift() {
        assert_eq!(
            parse_event(b"\x1BH", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('H'),
                KeyModifiers::ALT | KeyModifiers::SHIFT
            )))),
        );
    }

    #[test]
    fn test_alt_ctrl() {
        assert_eq!(
            parse_event(b"\x1B\x14", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('t'),
                KeyModifiers::ALT | KeyModifiers::CONTROL
            )))),
        );
    }

    #[rstest]
    #[case(b"\x1C", '\\')]
    #[case(b"\x1D", ']')]
    #[case(b"\x1E", '^')]
    #[case(b"\x1F", '_')]
    fn test_ctrl_special_chars(#[case] sequence: &[u8], #[case] expected: char) {
        assert_eq!(
            parse_event(sequence, false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char(expected),
                KeyModifiers::CONTROL
            )))),
        );
    }

    #[test]
    fn test_parse_event_subsequent_calls() {
        // The main purpose of this test is to check if we're passing
        // correct slice to other parse_ functions.

        // parse_csi_cursor_position
        assert_eq!(
            parse_event(b"\x1B[20;10R", false).unwrap(),
            Some(InternalEvent::CursorPosition(9, 19))
        );

        // parse_csi
        assert_eq!(
            parse_event(b"\x1B[D", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Left.into()))),
        );

        // parse_csi_modifier_key_code
        assert_eq!(
            parse_event(b"\x1B[2D", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::SHIFT
            ))))
        );

        // parse_csi_special_key_code
        assert_eq!(
            parse_event(b"\x1B[3~", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Delete.into()))),
        );

        // parse_csi_bracketed_paste
        #[cfg(feature = "bracketed-paste")]
        assert_eq!(
            parse_event(b"\x1B[200~on and on and on\x1B[201~", false).unwrap(),
            Some(InternalEvent::Event(Event::Paste(
                "on and on and on".to_string()
            ))),
        );

        // parse_csi_rxvt_mouse
        assert_eq!(
            parse_event(b"\x1B[32;30;40;M", false).unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 29,
                row: 39,
                modifiers: KeyModifiers::empty(),
            })))
        );

        // parse_csi_normal_mouse
        assert_eq!(
            parse_event(b"\x1B[M0\x60\x70", false).unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 63,
                row: 79,
                modifiers: KeyModifiers::CONTROL,
            })))
        );

        // parse_csi_sgr_mouse
        assert_eq!(
            parse_event(b"\x1B[<0;20;10;M", false).unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 19,
                row: 9,
                modifiers: KeyModifiers::empty(),
            })))
        );

        // parse_utf8_char
        assert_eq!(
            parse_event("Ž".as_bytes(), false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('Ž'),
                KeyModifiers::SHIFT
            )))),
        );
    }

    #[test]
    fn test_parse_event() {
        assert_eq!(
            parse_event(b"\t", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Tab.into()))),
        );
    }

    #[test]
    fn test_parse_ss3_keypad_enter() {
        assert_eq!(
            parse_event(b"\x1BOM", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(
                KeyEvent::from(KeyCode::Enter).with_state(KeyEventState::KEYPAD)
            ))),
        );
    }

    #[test]
    fn test_parse_csi_cursor_position() {
        assert_eq!(
            parse_csi_cursor_position(b"\x1B[20;10R").unwrap(),
            Some(InternalEvent::CursorPosition(9, 19))
        );
    }

    #[test]
    fn test_parse_csi() {
        assert_eq!(
            parse_csi(b"\x1B[D").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Left.into()))),
        );
    }

    #[test]
    fn test_parse_csi_modifier_key_code() {
        assert_eq!(
            parse_csi_modifier_key_code(b"\x1B[2D").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::SHIFT
            )))),
        );
    }

    #[test]
    fn test_parse_csi_special_key_code() {
        assert_eq!(
            parse_csi_special_key_code(b"\x1B[3~").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Delete.into()))),
        );
    }

    #[rstest]
    #[case(b"\x1B[11~", 1)]
    #[case(b"\x1B[12~", 2)]
    #[case(b"\x1B[13~", 3)]
    #[case(b"\x1B[14~", 4)]
    #[case(b"\x1B[15~", 5)]
    #[case(b"\x1B[17~", 6)]
    #[case(b"\x1B[18~", 7)]
    #[case(b"\x1B[19~", 8)]
    #[case(b"\x1B[20~", 9)]
    #[case(b"\x1B[21~", 10)]
    #[case(b"\x1B[23~", 11)]
    #[case(b"\x1B[24~", 12)]
    #[case(b"\x1B[25~", 13)]
    #[case(b"\x1B[26~", 14)]
    #[case(b"\x1B[28~", 15)]
    #[case(b"\x1B[29~", 16)]
    #[case(b"\x1B[31~", 17)]
    #[case(b"\x1B[32~", 18)]
    #[case(b"\x1B[33~", 19)]
    #[case(b"\x1B[34~", 20)]
    fn test_parse_csi_function_keys(#[case] sequence: &[u8], #[case] number: u8) {
        assert_eq!(
            parse_event(sequence, false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::F(number).into()))),
        );
    }

    #[rstest]
    #[case(1, KeyModifiers::NONE)]
    #[case(2, KeyModifiers::SHIFT)]
    #[case(3, KeyModifiers::ALT)]
    #[case(4, KeyModifiers::SHIFT | KeyModifiers::ALT)]
    #[case(5, KeyModifiers::CONTROL)]
    #[case(6, KeyModifiers::SHIFT | KeyModifiers::CONTROL)]
    #[case(7, KeyModifiers::ALT | KeyModifiers::CONTROL)]
    #[case(8, KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL)]
    fn test_parse_csi_function_key_modifiers_and_kind(
        #[case] mask: u8,
        #[case] modifiers: KeyModifiers,
        #[values(
            ("", KeyEventKind::Press),
            (":1", KeyEventKind::Press),
            (":2", KeyEventKind::Repeat),
            (":3", KeyEventKind::Release)
        )]
        (suffix, kind): (&str, KeyEventKind),
    ) {
        assert_eq!(
            parse_event(format!("\x1B[28;{mask}{suffix}~").as_bytes(), false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::F(15),
                modifiers,
                kind,
            )))),
        );
    }

    #[rstest]
    #[case(3, KeyCode::Delete)]
    #[case(11, KeyCode::F(1))]
    #[case(12, KeyCode::F(2))]
    #[case(13, KeyCode::F(3))]
    #[case(14, KeyCode::F(4))]
    #[case(15, KeyCode::F(5))]
    #[case(17, KeyCode::F(6))]
    #[case(18, KeyCode::F(7))]
    #[case(19, KeyCode::F(8))]
    #[case(20, KeyCode::F(9))]
    #[case(21, KeyCode::F(10))]
    #[case(23, KeyCode::F(11))]
    #[case(24, KeyCode::F(12))]
    fn test_parse_csi_special_key_code_with_alternate_codes(
        #[case] number: u8,
        #[case] code: KeyCode,
        #[values(":0", ":0:0")] alternates: &str,
    ) {
        assert_eq!(
            parse_event(format!("\x1B[{number}{alternates};2~").as_bytes(), false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                code,
                KeyModifiers::SHIFT,
            )))),
        );
    }

    #[rstest]
    #[case(b"\x1B[11:0;2:1~", KeyEventKind::Press)]
    #[case(b"\x1B[11:0;2:2~", KeyEventKind::Repeat)]
    #[case(b"\x1B[11:0;2:3~", KeyEventKind::Release)]
    fn test_parse_csi_special_key_code_with_alternate_codes_and_types(
        #[case] sequence: &[u8],
        #[case] kind: KeyEventKind,
    ) {
        assert_eq!(
            parse_event(sequence, false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::F(1),
                KeyModifiers::SHIFT,
                kind,
            )))),
        );
    }

    #[test]
    fn test_parse_csi_special_key_code_multiple_values_not_supported() {
        assert_eq!(
            parse_csi_special_key_code(b"\x1B[3;2~").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Delete,
                KeyModifiers::SHIFT
            )))),
        );
    }

    #[cfg(feature = "bracketed-paste")]
    #[test]
    fn test_parse_csi_bracketed_paste() {
        //
        assert_eq!(
            parse_event(b"\x1B[200~o", false).unwrap(),
            None,
            "A partial bracketed paste isn't parsed"
        );
        assert_eq!(
            parse_event(b"\x1B[200~o\x1B[2D", false).unwrap(),
            None,
            "A partial bracketed paste containing another escape code isn't parsed"
        );
        assert_eq!(
            parse_event(b"\x1B[200~o\x1B[2D\x1B[201~", false).unwrap(),
            Some(InternalEvent::Event(Event::Paste("o\x1B[2D".to_string())))
        );
    }

    #[test]
    fn test_parse_csi_focus() {
        assert_eq!(
            parse_csi(b"\x1B[O").unwrap(),
            Some(InternalEvent::Event(Event::FocusLost))
        );
    }

    #[test]
    fn test_parse_csi_rxvt_mouse() {
        assert_eq!(
            parse_csi_rxvt_mouse(b"\x1B[32;30;40;M").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 29,
                row: 39,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    #[test]
    fn test_parse_csi_normal_mouse() {
        assert_eq!(
            parse_csi_normal_mouse(b"\x1B[M0\x60\x70").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 63,
                row: 79,
                modifiers: KeyModifiers::CONTROL,
            })))
        );
    }

    // Regression: coord byte 32 (the protocol-encoded origin) used
    // to panic in debug (wrap to 65535 in release) because the
    // parser did `saturating_sub(32)` then `- 1`. Folded into a
    // single `saturating_sub(33)`; see the comment on the parser.
    #[test]
    fn test_parse_csi_normal_mouse_zero_coords_clamp() {
        assert_eq!(
            parse_csi_normal_mouse(b"\x1B[M\x20\x20\x20").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 0,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    // Pins the 1-indexed → 0-indexed mapping: byte 33 = column 1
    // on the wire → column 0 in the event; byte 34 on the row
    // axis → row 1.
    #[test]
    fn test_parse_csi_normal_mouse_one_is_zero_indexed() {
        assert_eq!(
            parse_csi_normal_mouse(b"\x1B[M\x20\x21\x22").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 1,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    // ESC [ M reaches this parser purely by byte pattern, so coord
    // bytes below the protocol floor (< 32) can arrive from pastes
    // containing terminal escape data, subprocess output emitting
    // VT100 DL (CSI M = Delete Line), or a garbled SGR-enable.
    // Must clamp to 0 rather than wrap or panic.
    #[test]
    fn test_parse_csi_normal_mouse_sub_protocol_bytes_clamp() {
        assert_eq!(
            parse_csi_normal_mouse(b"\x1B[M\x20\x10\x05").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 0,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    #[test]
    fn test_parse_csi_sgr_mouse() {
        assert_eq!(
            parse_csi_sgr_mouse(b"\x1B[<0;20;10;M").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 19,
                row: 9,
                modifiers: KeyModifiers::empty(),
            })))
        );
        assert_eq!(
            parse_csi_sgr_mouse(b"\x1B[<0;20;10M").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 19,
                row: 9,
                modifiers: KeyModifiers::empty(),
            })))
        );
        assert_eq!(
            parse_csi_sgr_mouse(b"\x1B[<0;20;10;m").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 19,
                row: 9,
                modifiers: KeyModifiers::empty(),
            })))
        );
        assert_eq!(
            parse_csi_sgr_mouse(b"\x1B[<0;20;10m").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 19,
                row: 9,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    // Regression: column or row of 0 in an SGR mouse sequence used
    // to panic in debug (wrap to 65535 in release) because the
    // parser unconditionally subtracted 1 from the wire value.
    #[test]
    fn test_parse_csi_sgr_mouse_zero_coords_clamp() {
        assert_eq!(
            parse_csi_sgr_mouse(b"\x1B[<0;0;0M").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 0,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    // Pins the 1-indexed → 0-indexed mapping for the SGR parser:
    // wire value 1 lands at coordinate 0.
    #[test]
    fn test_parse_csi_sgr_mouse_one_is_zero_indexed() {
        assert_eq!(
            parse_csi_sgr_mouse(b"\x1B[<0;1;2M").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 1,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    // https://www.php.net/manual/en/reference.pcre.pattern.modifiers.php#54805
    #[rstest]
    #[case::ascii(b"a", 'a')]
    #[case::two_octets(&[0xC3, 0xB1], 'ñ')]
    #[case::three_octets(&[0xE2, 0x81, 0xA1], '\u{2061}')]
    #[case::four_octets(&[0xF0, 0x90, 0x8C, 0xBC], '𐌼')]
    fn test_utf8(#[case] bytes: &[u8], #[case] expected: char) {
        assert_eq!(parse_utf8_char(bytes).unwrap(), Some(expected));
    }

    #[rstest]
    #[case::bad_second_of_two(&[0xC3, 0x28])]
    #[case::bad_first_octet(&[0xA0, 0xA1])]
    #[case::bad_second_of_three(&[0xE2, 0x28, 0xA1])]
    #[case::bad_third_of_three(&[0xE2, 0x82, 0x28])]
    #[case::bad_second_of_four(&[0xF0, 0x28, 0x8C, 0xBC])]
    #[case::bad_third_of_four(&[0xF0, 0x90, 0x28, 0xBC])]
    #[case::bad_second_and_fourth_of_four(&[0xF0, 0x28, 0x8C, 0x28])]
    #[case::bad_fourth_of_four(&[0xF0, 0x90, 0x8C, 0x28])]
    fn test_invalid_utf8(#[case] bytes: &[u8]) {
        assert!(parse_utf8_char(bytes).is_err());
    }

    #[test]
    fn test_parse_char_event_lowercase() {
        assert_eq!(
            parse_event(b"c", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::empty()
            )))),
        );
    }

    #[test]
    fn test_parse_char_event_uppercase() {
        assert_eq!(
            parse_event(b"C", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('C'),
                KeyModifiers::SHIFT
            )))),
        );
    }

    #[test]
    fn test_parse_basic_csi_u_encoded_key_code() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::empty()
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;2u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('A'),
                KeyModifiers::SHIFT
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;7u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::ALT | KeyModifiers::CONTROL
            )))),
        );
    }

    #[rstest]
    #[case(b"\x1B[13u", KeyCode::Enter, KeyModifiers::empty())]
    #[case(b"\x1B[27u", KeyCode::Esc, KeyModifiers::empty())]
    #[case(b"\x1B[57358u", KeyCode::CapsLock, KeyModifiers::empty())]
    #[case(b"\x1B[57376u", KeyCode::F(13), KeyModifiers::empty())]
    #[case(
        b"\x1B[57428u",
        KeyCode::Media(MediaKeyCode::Play),
        KeyModifiers::empty()
    )]
    #[case(
        b"\x1B[57441u",
        KeyCode::Modifier(ModifierKeyCode::LeftShift),
        KeyModifiers::SHIFT
    )]
    fn test_parse_basic_csi_u_encoded_key_code_special_keys(
        #[case] sequence: &[u8],
        #[case] code: KeyCode,
        #[case] modifiers: KeyModifiers,
    ) {
        assert_eq!(
            parse_csi_u_encoded_key_code(sequence).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                code, modifiers
            )))),
        );
    }

    #[test]
    fn test_parse_csi_u_encoded_keypad_code() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57399u").unwrap(),
            Some(InternalEvent::Event(Event::Key(
                KeyEvent::new_with_kind_and_state(
                    KeyCode::Char('0'),
                    KeyModifiers::empty(),
                    KeyEventKind::Press,
                    KeyEventState::KEYPAD,
                )
            ))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57419u").unwrap(),
            Some(InternalEvent::Event(Event::Key(
                KeyEvent::new_with_kind_and_state(
                    KeyCode::Up,
                    KeyModifiers::empty(),
                    KeyEventKind::Press,
                    KeyEventState::KEYPAD,
                )
            ))),
        );
    }

    #[test]
    fn test_parse_csi_u_encoded_key_code_with_types() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;1u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('a'),
                KeyModifiers::empty(),
                KeyEventKind::Press,
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;1:1u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('a'),
                KeyModifiers::empty(),
                KeyEventKind::Press,
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;5:1u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('a'),
                KeyModifiers::CONTROL,
                KeyEventKind::Press,
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;1:2u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('a'),
                KeyModifiers::empty(),
                KeyEventKind::Repeat,
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;1:3u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('a'),
                KeyModifiers::empty(),
                KeyEventKind::Release,
            )))),
        );
    }

    #[test]
    fn test_parse_csi_u_encoded_key_code_has_modifier_on_modifier_press() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57449u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Modifier(ModifierKeyCode::RightAlt),
                KeyModifiers::ALT,
                KeyEventKind::Press,
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57449;3:3u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Modifier(ModifierKeyCode::RightAlt),
                KeyModifiers::ALT,
                KeyEventKind::Release,
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57450u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Modifier(ModifierKeyCode::RightSuper),
                KeyModifiers::SUPER,
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57451u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Modifier(ModifierKeyCode::RightHyper),
                KeyModifiers::HYPER,
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57452u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Modifier(ModifierKeyCode::RightMeta),
                KeyModifiers::META,
            )))),
        );
    }

    #[test]
    fn test_parse_csi_u_encoded_key_code_with_extra_modifiers() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;9u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::SUPER
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;17u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::HYPER,
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;33u").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::META,
            )))),
        );
    }

    #[test]
    fn test_parse_csi_u_encoded_key_code_with_extra_state() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;65u").unwrap(),
            Some(InternalEvent::Event(Event::Key(
                KeyEvent::new_with_kind_and_state(
                    KeyCode::Char('a'),
                    KeyModifiers::empty(),
                    KeyEventKind::Press,
                    KeyEventState::CAPS_LOCK,
                )
            ))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[49;129u").unwrap(),
            Some(InternalEvent::Event(Event::Key(
                KeyEvent::new_with_kind_and_state(
                    KeyCode::Char('1'),
                    KeyModifiers::empty(),
                    KeyEventKind::Press,
                    KeyEventState::NUM_LOCK,
                )
            ))),
        );
    }

    #[test]
    fn test_parse_csi_u_with_shifted_keycode() {
        assert_eq!(
            // A-S-9 is equivalent to A-(
            parse_event(b"\x1B[57:40;4u", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('('),
                KeyModifiers::ALT,
            )))),
        );
        assert_eq!(
            // A-S-minus is equivalent to A-_
            parse_event(b"\x1B[45:95;4u", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('_'),
                KeyModifiers::ALT,
            )))),
        );
    }

    #[test]
    fn test_parse_csi_special_key_code_with_types() {
        assert_eq!(
            parse_event(b"\x1B[;1:3B", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Down,
                KeyModifiers::empty(),
                KeyEventKind::Release,
            )))),
        );
        assert_eq!(
            parse_event(b"\x1B[1;1:3B", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Down,
                KeyModifiers::empty(),
                KeyEventKind::Release,
            )))),
        );
    }

    #[test]
    fn test_parse_csi_numbered_escape_code_with_types() {
        assert_eq!(
            parse_event(b"\x1B[5;1:3~", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::PageUp,
                KeyModifiers::empty(),
                KeyEventKind::Release,
            )))),
        );
        assert_eq!(
            parse_event(b"\x1B[6;5:3~", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::PageDown,
                KeyModifiers::CONTROL,
                KeyEventKind::Release,
            )))),
        );
    }

    #[test]
    fn test_parse_csi_modify_other_keys() {
        // xterm modifyOtherKeys: CSI 27 ; modifiers ; codepoint ~
        assert_eq!(
            parse_event(b"\x1B[27;5;13~", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::CONTROL,
            )))),
        );
        assert_eq!(
            parse_event(b"\x1B[27;5;127~", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Backspace,
                KeyModifiers::CONTROL,
            )))),
        );
        assert_eq!(
            parse_event(b"\x1B[27;2;9~", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::BackTab,
                KeyModifiers::SHIFT,
            )))),
        );
        assert_eq!(
            parse_event(b"\x1B[27;6;65~", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('A'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            )))),
        );
    }

    #[test]
    #[cfg(not(feature = "unknown-sequences"))]
    fn test_unrecognised_csi_private_mode_is_error_not_incomplete() {
        // DECRPM reply CSI ? 2026 ; 2 $ y — final byte ends the sequence.
        // Returning Ok(None) wedges the reader and swallows later input (#1104).
        let r = parse_event(b"\x1B[?2026;2$y", false);
        assert!(
            r.is_err(),
            "finished unrecognised CSI ? sequence must be Err, got {r:?}"
        );
        // Color-scheme report CSI ? 997 ; 1 n
        let r = parse_event(b"\x1B[?997;1n", false);
        assert!(
            r.is_err(),
            "finished unrecognised CSI ? sequence must be Err, got {r:?}"
        );
    }

    #[rstest]
    #[case("0", KeyboardEnhancementFlags::empty())]
    #[case("8", KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES)]
    #[case("15", KeyboardEnhancementFlags::all())]
    #[case::ignores_unsupported_16("24", KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES)]
    #[case::ignores_future_flags("257", KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)]
    #[case::ignores_extra_parameters(
        "8;1",
        KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
    )]
    fn test_parse_csi_keyboard_enhancement_flags(
        #[case] reply: &str,
        #[case] expected: KeyboardEnhancementFlags,
    ) {
        assert_eq!(
            parse_event(format!("\x1B[?{reply}u").as_bytes(), false).unwrap(),
            Some(InternalEvent::KeyboardEnhancementFlags(expected)),
        );
    }

    #[rstest]
    #[case::missing("")]
    #[case::not_a_number("x")]
    fn test_parse_csi_keyboard_enhancement_flags_rejects_malformed_reply(#[case] reply: &str) {
        // The `u` ends the sequence, so waiting for more bytes would swallow the following input.
        let r = parse_event(format!("\x1B[?{reply}u").as_bytes(), false);
        assert!(
            !matches!(
                r,
                Ok(None) | Ok(Some(InternalEvent::KeyboardEnhancementFlags(_)))
            ),
            "got {r:?}"
        );
    }

    #[test]
    fn test_csi_with_greater_than_marker_does_not_become_keys() {
        // XTVERSION is a DCS, but the Secondary Device Attributes reply is CSI > … c. crossterm
        // used to give up at the `>` and read the rest as keystrokes.
        let bytes = b"\x1B[>1;10;0c";
        let mut buffer = Vec::new();
        for byte in bytes {
            buffer.push(*byte);
            let r = parse_event(&buffer, true);
            if buffer.len() < bytes.len() {
                assert_eq!(r.unwrap(), None, "after {buffer:?}");
            } else {
                assert!(!matches!(r, Ok(Some(InternalEvent::Event(Event::Key(_))))));
            }
        }
    }

    #[test]
    fn test_csi_with_invalid_byte_is_error() {
        // A control character can't be part of a CSI sequence, so the parser stops instead of
        // swallowing the Enter that follows.
        assert!(parse_event(b"\x1B[12\r", true).is_err());
    }

    #[cfg(feature = "unknown-sequences")]
    mod unknown_sequences {
        use rstest::rstest;

        use super::super::*;

        fn csi(params: &str, intermediates: &str, final_byte: char) -> Option<InternalEvent> {
            Some(InternalEvent::Event(Event::Sequence(Sequence::Csi(
                Csi::new(params, intermediates, final_byte),
            ))))
        }

        fn osc(data: &[u8]) -> Option<InternalEvent> {
            Some(InternalEvent::Event(Event::Sequence(Sequence::Osc(
                data.to_vec(),
            ))))
        }

        fn dcs(data: &[u8]) -> Option<InternalEvent> {
            Some(InternalEvent::Event(Event::Sequence(Sequence::Dcs(
                data.to_vec(),
            ))))
        }

        /// Feeds the bytes one at a time, as the reader does, and checks that nothing comes out
        /// before the last one.
        fn feed(bytes: &[u8]) -> io::Result<Option<InternalEvent>> {
            for end in 1..bytes.len() {
                assert_eq!(
                    parse_event(&bytes[..end], true).unwrap(),
                    None,
                    "event after {:?}",
                    &bytes[..end]
                );
            }
            parse_event(bytes, false)
        }

        #[rstest]
        // OSC 508 support query reply (DECRPM).
        #[case::decrpm(b"\x1B[?2508;2$y", "?2508;2", "$", 'y')]
        // OSC 508 messages: capabilities, demand, idle, a click and a custom action.
        #[case::osc508_capabilities(
            b"\x1B[?508;1;1;4;1024;10000;7y",
            "?508;1;1;4;1024;10000;7",
            "",
            'y'
        )]
        #[case::osc508_demand(b"\x1B[?508;2y", "?508;2", "", 'y')]
        #[case::osc508_idle(b"\x1B[?508;3y", "?508;3", "", 'y')]
        #[case::osc508_click(b"\x1B[?508;4;0;6;1y", "?508;4;0;6;1", "", 'y')]
        #[case::osc508_custom_action(b"\x1B[?508;4;0;5;12;3y", "?508;4;0;5;12;3", "", 'y')]
        // Colour scheme report.
        #[case::color_scheme(b"\x1B[?997;1n", "?997;1", "", 'n')]
        // Secondary Device Attributes.
        #[case::da2(b"\x1B[>1;10;0c", ">1;10;0", "", 'c')]
        // Tertiary Device Attributes is a DCS, but some terminals answer DA3 with CSI = … c.
        #[case::equals(b"\x1B[=1c", "=1", "", 'c')]
        // DECRPM for an ANSI mode, and a window size report.
        #[case::ansi_decrpm(b"\x1B[4;2$y", "4;2", "$", 'y')]
        #[case::window_size(b"\x1B[8;24;80t", "8;24;80", "", 't')]
        fn test_unknown_csi(
            #[case] bytes: &[u8],
            #[case] params: &str,
            #[case] intermediates: &str,
            #[case] final_byte: char,
        ) {
            assert_eq!(feed(bytes).unwrap(), csi(params, intermediates, final_byte));
        }

        #[test]
        fn test_known_csi_still_parses() {
            assert_eq!(
                parse_event(b"\x1B[?1u", false).unwrap(),
                Some(InternalEvent::KeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                ))
            );
            assert_eq!(
                parse_event(b"\x1B[?64;1c", false).unwrap(),
                Some(InternalEvent::PrimaryDeviceAttributes)
            );
            assert_eq!(
                parse_event(b"\x1B[A", false).unwrap(),
                Some(InternalEvent::Event(Event::Key(KeyCode::Up.into())))
            );
            assert_eq!(
                parse_event(b"\x1B[20;10R", false).unwrap(),
                Some(InternalEvent::CursorPosition(9, 19))
            );
            assert!(matches!(
                parse_event(b"\x1B[<0;20;10M", false).unwrap(),
                Some(InternalEvent::Event(Event::Mouse(_)))
            ));
        }

        #[test]
        fn test_unknown_final_after_known_prefix() {
            // A numbered sequence with a final byte no key uses.
            assert_eq!(
                parse_event(b"\x1B[1;2X", false).unwrap(),
                csi("1;2", "", 'X')
            );
            // CSI < with a final byte other than the mouse's M or m.
            assert_eq!(parse_event(b"\x1B[<1u", false).unwrap(), csi("<1", "", 'u'));
        }

        #[rstest]
        // OSC 508 text action, ST-terminated.
        #[case::osc508_set_value(
            b"\x1B]508;t=action:node=2:do=set_value;eyJ2YWx1ZSI6ImNhcmdvIHQifQ\x1B\\",
            b"508;t=action:node=2:do=set_value;eyJ2YWx1ZSI6ImNhcmdvIHQifQ"
        )]
        // Background colour reply, BEL-terminated.
        #[case::osc11_bel(b"\x1B]11;rgb:1e1e/1e1e/2e2e\x07", b"11;rgb:1e1e/1e1e/2e2e")]
        // UTF-8 survives.
        #[case::osc2_utf8("\x1B]2;h\u{e9}llo\x1B\\".as_bytes(), "2;h\u{e9}llo".as_bytes())]
        fn test_osc(#[case] bytes: &[u8], #[case] data: &[u8]) {
            assert_eq!(feed(bytes).unwrap(), osc(data));
        }

        #[rstest]
        // DECRQSS reply for SGR.
        #[case::decrqss(b"\x1BP1$r0m\x1B\\", b"1$r0m")]
        // XTVERSION.
        #[case::xtversion(b"\x1BP>|ghostty 1.2.0\x1B\\", b">|ghostty 1.2.0")]
        // XTGETTCAP.
        #[case::xtgettcap(b"\x1BP1+r524742=382F382F38\x1B\\", b"1+r524742=382F382F38")]
        fn test_dcs(#[case] bytes: &[u8], #[case] data: &[u8]) {
            assert_eq!(feed(bytes).unwrap(), dcs(data));
        }

        #[test]
        fn test_apc() {
            // kitty graphics protocol reply (#834).
            assert_eq!(
                feed(b"\x1B_Gi=31;OK\x1B\\").unwrap(),
                Some(InternalEvent::Event(Event::Sequence(Sequence::Apc(
                    b"Gi=31;OK".to_vec()
                ))))
            );
            // Alt+_ on its own is still a key.
            assert!(matches!(
                parse_event(b"\x1B_", false).unwrap(),
                Some(InternalEvent::Event(Event::Key(_)))
            ));
        }

        #[test]
        fn test_alt_bracket_and_alt_shift_p_still_work() {
            // When `ESC ]` or `ESC P` is all there is, it's a key.
            assert_eq!(
                parse_event(b"\x1B]", false).unwrap(),
                Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                    KeyCode::Char(']'),
                    KeyModifiers::ALT
                ))))
            );
            assert_eq!(
                parse_event(b"\x1BP", false).unwrap(),
                Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                    KeyCode::Char('P'),
                    KeyModifiers::ALT | KeyModifiers::SHIFT
                ))))
            );
            // With more input in the same read, the parser waits for the next byte, and only a
            // parameter byte makes it a sequence.
            assert_eq!(parse_event(b"\x1B]", true).unwrap(), None);
            assert!(matches!(
                parse_event(b"\x1B]x", true).unwrap(),
                Some(InternalEvent::Event(Event::Key(_)))
            ));
        }

        #[test]
        fn test_string_sequence_gives_up_on_control_characters() {
            // Alt+] then 1 then Enter: the Enter ends the would-be OSC instead of being
            // swallowed until a terminator turns up.
            assert_eq!(parse_event(b"\x1B]1", true).unwrap(), None);
            assert!(parse_event(b"\x1B]1\r", true).is_err());
            // ESC followed by anything but `\` cancels it too.
            assert_eq!(parse_event(b"\x1BP1$r\x1B", true).unwrap(), None);
            assert!(parse_event(b"\x1BP1$r\x1B[", true).is_err());
        }

        #[test]
        fn test_sequence_round_trips_to_bytes() {
            for bytes in [
                &b"\x1B[?2508;2$y"[..],
                b"\x1B]508;t=action:node=2:do=set_value;eyJ9\x1B\\",
                b"\x1BP1$r0m\x1B\\",
            ] {
                let Some(InternalEvent::Event(Event::Sequence(sequence))) =
                    parse_event(bytes, false).unwrap()
                else {
                    panic!("no sequence for {bytes:?}");
                };
                assert_eq!(sequence.to_bytes(), bytes);
            }
        }
    }
}
