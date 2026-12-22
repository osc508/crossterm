//! Sends a few terminal queries and prints the replies, which crossterm passes on as
//! `Event::Sequence` instead of dropping them or reading them as keystrokes.
//!
//! cargo run --example event-read-sequences --features unknown-sequences

use std::io::{self, Write};

use crossterm::{
    event::{Event, KeyCode, Sequence, read},
    terminal::{disable_raw_mode, enable_raw_mode},
};

const QUERIES: &[(&str, &str)] = &[
    ("DECRQM 2026 (synchronized output)", "\x1B[?2026$p"),
    ("DECRQM 2508 (OSC 508)", "\x1B[?2508$p"),
    ("Secondary Device Attributes", "\x1B[>c"),
    ("XTVERSION", "\x1B[>q"),
    ("OSC 11 (background colour)", "\x1B]11;?\x1B\\"),
    ("DECRQSS SGR", "\x1BP$qm\x1B\\"),
];

fn main() -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    for (name, query) in QUERIES {
        println!("Sent {name}\r");
        write!(stdout, "{query}")?;
    }
    stdout.flush()?;
    println!("Press keys to see that they still arrive. Esc quits.\r");

    let result = loop {
        match read() {
            Ok(Event::Sequence(sequence)) => {
                let kind = match &sequence {
                    Sequence::Csi(_) => "CSI",
                    Sequence::Osc(_) => "OSC",
                    Sequence::Dcs(_) => "DCS",
                    Sequence::Apc(_) => "APC",
                    _ => "other",
                };
                println!(
                    "{kind}: {:?}\r",
                    String::from_utf8_lossy(&sequence.to_bytes()).replace('\x1B', "ESC ")
                );
            }
            Ok(Event::Key(key)) if key.code == KeyCode::Esc => break Ok(()),
            Ok(event) => println!("{event:?}\r"),
            Err(e) => break Err(e),
        }
    };

    disable_raw_mode()?;
    result
}
