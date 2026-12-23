/// A control sequence from the terminal that crossterm has no event of its own for.
///
/// Terminals answer queries (DECRQM, XTVERSION, OSC 10/11 colour queries, DECRQSS, ...) and send
/// protocol messages on the program's input, mixed in with keystrokes. crossterm parses the ones
/// it knows into [`Event::Key`](crate::event::Event::Key), [`Event::Mouse`](crate::event::Event::Mouse)
/// and so on. Every other complete CSI, OSC, DCS or APC sequence arrives whole as
/// [`Event::Sequence`](crate::event::Event::Sequence), so it is never turned into keystrokes and
/// the program can read the reply itself.
///
/// Only emitted with the `unknown-sequences` feature. On Windows the console turns the sequences it
/// knows into input events of its own, so any sequence that reaches crossterm arrives as one of
/// these.
///
/// # Examples
///
/// ```no_run
/// use crossterm::event::{read, Event, Sequence};
///
/// // ESC [ ? 2026 $ p asks whether synchronized output is supported.
/// if let Event::Sequence(Sequence::Csi(csi)) = read()? {
///     // ESC [ ? 2026 ; 2 $ y
///     if csi.private_marker() == Some('?') && csi.intermediates == "$" && csi.final_byte == 'y' {
///         let params: Vec<_> = csi.numeric_params().collect();
///         println!("DECRPM {params:?}");
///     }
/// }
/// # Ok::<(), std::io::Error>(())
/// ```
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, PartialOrd, Ord, PartialEq, Eq, Clone, Hash)]
#[non_exhaustive]
pub enum Sequence {
    /// A Control Sequence Introducer sequence, `ESC [ … final`.
    Csi(Csi),
    /// An Operating System Command, `ESC ] … ST`. Holds the bytes between `ESC ]` and the
    /// terminator (BEL or `ESC \`), such as `11;rgb:0000/0000/0000`.
    Osc(Vec<u8>),
    /// A Device Control String, `ESC P … ESC \`. Holds the bytes between `ESC P` and `ESC \`,
    /// such as `1$r0m`.
    Dcs(Vec<u8>),
    /// An Application Program Command, `ESC _ … ESC \`, such as a reply from kitty's graphics
    /// protocol. Holds the bytes between `ESC _` and `ESC \`, such as `Gi=31;OK`.
    Apc(Vec<u8>),
}

/// The parts of a CSI sequence, as ECMA-48 divides them.
///
/// `ESC [ ? 508 ; 4 ; 0 ; 6 ; 1 y` has the parameters `?508;4;0;6;1`, no intermediates and the
/// final byte `y`. `ESC [ ? 2508 ; 2 $ y` has the parameters `?2508;2`, the intermediates `$` and
/// the final byte `y`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, PartialOrd, Ord, PartialEq, Eq, Clone, Hash)]
#[non_exhaustive]
pub struct Csi {
    /// The parameter bytes (0x30–0x3F), including a private marker such as `?` or `>`.
    pub params: String,
    /// The intermediate bytes (0x20–0x2F), such as `$` in DECRPM.
    pub intermediates: String,
    /// The final byte (0x40–0x7E).
    pub final_byte: char,
}

impl Csi {
    /// Creates a CSI sequence from its parts.
    pub fn new(
        params: impl Into<String>,
        intermediates: impl Into<String>,
        final_byte: char,
    ) -> Self {
        Csi {
            params: params.into(),
            intermediates: intermediates.into(),
            final_byte,
        }
    }

    /// The private marker (`<`, `=`, `>` or `?`) the parameters start with, if any.
    pub fn private_marker(&self) -> Option<char> {
        self.params
            .chars()
            .next()
            .filter(|c| matches!(c, '<'..='?'))
    }

    /// The parameters after any private marker, split at `;`. Empty parameters and ones that
    /// aren't plain decimal numbers (such as kitty's `1:2` sub-parameters) are `None`.
    pub fn numeric_params(&self) -> impl Iterator<Item = Option<u32>> + '_ {
        let params = match self.private_marker() {
            Some(marker) => &self.params[marker.len_utf8()..],
            None => &self.params[..],
        };
        params.split(';').map(|p| p.parse().ok())
    }
}

impl Sequence {
    /// The sequence as the terminal sent it, with OSC, DCS and APC terminated by `ESC \`.
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            Sequence::Csi(csi) => {
                let mut bytes = b"\x1B[".to_vec();
                bytes.extend_from_slice(csi.params.as_bytes());
                bytes.extend_from_slice(csi.intermediates.as_bytes());
                bytes.push(csi.final_byte as u8);
                bytes
            }
            Sequence::Osc(data) => [b"\x1B]", &data[..], b"\x1B\\"].concat(),
            Sequence::Dcs(data) => [b"\x1BP", &data[..], b"\x1B\\"].concat(),
            Sequence::Apc(data) => [b"\x1B_", &data[..], b"\x1B\\"].concat(),
        }
    }
}

/// Finds sequences in the characters that a Windows console passes on from the terminal one at a
/// time. Unlike Unix's bytes these are never mixed up with keys, which have a virtual key code, so
/// `ESC ]` is always the start of a sequence and never Alt+].
#[cfg(any(windows, test))]
#[derive(Debug, Default)]
pub(crate) struct Collector {
    /// The sequence so far, in UTF-16.
    units: Vec<u16>,
}

/// What a [`Collector`] makes of a character.
#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Collected {
    /// It continues or starts a sequence.
    Pending,
    /// It ends a sequence.
    Complete(Sequence),
    /// It isn't part of a sequence, and neither is anything collected before it.
    Rejected,
}

#[cfg(any(windows, test))]
impl Collector {
    /// The longest sequence to collect before giving up on it.
    const MAX_LEN: usize = 1024 * 1024;

    /// Forgets the sequence so far.
    pub(crate) fn clear(&mut self) {
        self.units.clear();
    }

    /// Takes the next character, a UTF-16 code unit.
    pub(crate) fn push(&mut self, unit: u16) -> Collected {
        let collected = self.collect(unit);
        if collected != Collected::Pending {
            self.clear();
        }
        collected
    }

    fn collect(&mut self, unit: u16) -> Collected {
        const ESC: u16 = 0x1B;
        const BEL: u16 = 0x07;

        self.units.push(unit);
        let units = &self.units[..];
        let kind = match units {
            [ESC] => return Collected::Pending,
            [ESC, kind, ..] => u8::try_from(*kind).unwrap_or_default(),
            _ => return Collected::Rejected,
        };
        let is_first = units.len() == 2;
        let body = &units[2..];
        match kind {
            _ if units.len() > Self::MAX_LEN => Collected::Rejected,
            b'[' | b']' | b'P' | b'_' if is_first => Collected::Pending,
            b'[' => Self::csi(body),
            b']' | b'P' | b'_' => {
                let data = match body {
                    [data @ .., ESC, 0x5C] => data,
                    [data @ .., BEL] if kind == b']' => data,
                    [.., ESC] => return Collected::Pending,
                    [.., ESC, _] | [.., 0x00..=0x1F | 0x7F] => return Collected::Rejected,
                    _ => return Collected::Pending,
                };
                let data = String::from_utf16_lossy(data).into_bytes();
                Collected::Complete(match kind {
                    b']' => Sequence::Osc(data),
                    b'P' => Sequence::Dcs(data),
                    _ => Sequence::Apc(data),
                })
            }
            _ => Collected::Rejected,
        }
    }

    /// Parses what follows `ESC [`: parameters, intermediates and one final byte (ECMA-48).
    fn csi(body: &[u16]) -> Collected {
        let params = body.iter().take_while(|c| matches!(c, 0x30..=0x3F)).count();
        let rest = &body[params..];
        let intermediates = rest.iter().take_while(|c| matches!(c, 0x20..=0x2F)).count();
        match rest[intermediates..] {
            [] => Collected::Pending,
            [last @ 0x40..=0x7E] => Collected::Complete(Sequence::Csi(Csi::new(
                String::from_utf16_lossy(&body[..params]),
                String::from_utf16_lossy(&rest[..intermediates]),
                char::from(last as u8),
            ))),
            _ => Collected::Rejected,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a collector makes of each character that isn't in the middle of a sequence.
    fn collect(input: &str) -> Vec<Collected> {
        let mut collector = Collector::default();
        input
            .encode_utf16()
            .map(|unit| collector.push(unit))
            .filter(|collected| *collected != Collected::Pending)
            .collect()
    }

    #[test]
    fn test_collects_sequences() {
        assert_eq!(
            collect(
                "\x1B[?2508;2$y\x1B]508;t=a;é👋\x1B\\\x1B]11;x\x07\x1BP1$r0m\x1B\\\x1B_G\x1B\\\x1B[A"
            ),
            [
                Sequence::Csi(Csi::new("?2508;2", "$", 'y')),
                Sequence::Osc("508;t=a;é👋".into()),
                Sequence::Osc(b"11;x".to_vec()),
                Sequence::Dcs(b"1$r0m".to_vec()),
                Sequence::Apc(b"G".to_vec()),
                Sequence::Csi(Csi::new("", "", 'A')),
            ]
            .map(Collected::Complete)
        );
    }

    #[test]
    fn test_waits_for_the_rest_of_a_sequence() {
        for input in [
            "\x1B",
            "\x1B[",
            "\x1B[?25",
            "\x1B[1 ",
            "\x1B]508;",
            "\x1B]508;a\x1B",
        ] {
            assert_eq!(collect(input), [], "{input:?}");
        }
    }

    #[test]
    fn test_rejects_what_cant_be_a_sequence() {
        for input in [
            "a",
            "\x1Ba",
            "\x1B\x1B",
            "\x1B[1\r",
            "\x1B[é",
            "\x1B]1\r",
            "\x1BP1\x07",
            "\x1B]1\x1Bx",
        ] {
            assert_eq!(
                collect(input).last(),
                Some(&Collected::Rejected),
                "{input:?}"
            );
            assert_eq!(
                collect(&format!("{input}\x1B[A")).len(),
                collect(input).len() + 1
            );
        }
    }

    #[test]
    fn test_numeric_params() {
        let csi = Csi::new("?508;4;0;6;1", "", 'y');
        assert_eq!(csi.private_marker(), Some('?'));
        assert_eq!(
            csi.numeric_params().collect::<Vec<_>>(),
            vec![Some(508), Some(4), Some(0), Some(6), Some(1)]
        );

        let csi = Csi::new("1;;2:3", "", 'z');
        assert_eq!(csi.private_marker(), None);
        assert_eq!(
            csi.numeric_params().collect::<Vec<_>>(),
            vec![Some(1), None, None]
        );
    }

    #[test]
    fn test_to_bytes() {
        assert_eq!(
            Sequence::Csi(Csi::new("?2508;2", "$", 'y')).to_bytes(),
            b"\x1B[?2508;2$y"
        );
        assert_eq!(
            Sequence::Osc(b"11;rgb:0/0/0".to_vec()).to_bytes(),
            b"\x1B]11;rgb:0/0/0\x1B\\"
        );
        assert_eq!(
            Sequence::Dcs(b"1$r0m".to_vec()).to_bytes(),
            b"\x1BP1$r0m\x1B\\"
        );
        assert_eq!(
            Sequence::Apc(b"Gi=31;OK".to_vec()).to_bytes(),
            b"\x1B_Gi=31;OK\x1B\\"
        );
    }
}
