/// A control sequence from the terminal that crossterm has no event of its own for.
///
/// Terminals answer queries (DECRQM, XTVERSION, OSC 10/11 colour queries, DECRQSS, ...) and send
/// protocol messages on the program's input, mixed in with keystrokes. crossterm parses the ones
/// it knows into [`Event::Key`](crate::event::Event::Key), [`Event::Mouse`](crate::event::Event::Mouse)
/// and so on. Every other complete CSI, OSC, DCS or APC sequence arrives whole as
/// [`Event::Sequence`](crate::event::Event::Sequence), so it is never turned into keystrokes and
/// the program can read the reply itself.
///
/// Only emitted on Unix, with the `unknown-sequences` feature.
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

#[cfg(test)]
mod tests {
    use super::*;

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
