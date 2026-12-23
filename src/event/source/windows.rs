use std::time::Duration;

#[cfg(feature = "unknown-sequences")]
use crossterm_winapi::KeyEventRecord;
use crossterm_winapi::{Console, Handle, InputRecord};
#[cfg(feature = "unknown-sequences")]
use std::collections::VecDeque;

use crate::event::{
    Event,
    sys::windows::{parse::MouseButtonsPressed, poll::WinApiPoll},
};

#[cfg(feature = "unknown-sequences")]
use crate::event::sequence::{Collected, Collector, Sequence};
#[cfg(feature = "event-stream")]
use crate::event::sys::Waker;
use crate::event::{
    internal::InternalEvent,
    source::EventSource,
    sys::windows::parse::{handle_key_event, handle_mouse_event},
    timeout::PollTimeout,
};

pub(crate) struct WindowsEventSource {
    console: Console,
    poll: WinApiPoll,
    surrogate_buffer: Option<u16>,
    mouse_buttons_pressed: MouseButtonsPressed,
    #[cfg(feature = "unknown-sequences")]
    sequences: Sequences,
}

impl WindowsEventSource {
    pub(crate) fn new() -> std::io::Result<WindowsEventSource> {
        let console = Console::from(Handle::current_in_handle()?);
        Ok(WindowsEventSource {
            console,

            #[cfg(not(feature = "event-stream"))]
            poll: WinApiPoll::new(),
            #[cfg(feature = "event-stream")]
            poll: WinApiPoll::new()?,

            surrogate_buffer: None,
            mouse_buttons_pressed: MouseButtonsPressed::default(),
            #[cfg(feature = "unknown-sequences")]
            sequences: Sequences::default(),
        })
    }
}

impl EventSource for WindowsEventSource {
    fn try_read(&mut self, timeout: Option<Duration>) -> std::io::Result<Option<InternalEvent>> {
        let poll_timeout = PollTimeout::new(timeout);

        loop {
            #[cfg(feature = "unknown-sequences")]
            while let Some(input) = self.sequences.ready.pop_front() {
                let event = match input {
                    Input::Sequence(sequence) => Some(Event::Sequence(sequence)),
                    Input::Key(record) => handle_key_event(record, &mut self.surrogate_buffer),
                };
                if let Some(event) = event {
                    return Ok(Some(InternalEvent::Event(event)));
                }
            }

            if let Some(event_ready) = self.poll.poll(poll_timeout.leftover())? {
                let number = self.console.number_of_console_input_events()?;
                if event_ready && number != 0 {
                    let event = match self.console.read_single_input_event()? {
                        #[cfg(feature = "unknown-sequences")]
                        InputRecord::KeyEvent(record) => {
                            self.sequences.push(record);
                            if self.console.number_of_console_input_events()? == 0 {
                                self.sequences.end_of_input();
                            }
                            continue;
                        }
                        #[cfg(not(feature = "unknown-sequences"))]
                        InputRecord::KeyEvent(record) => {
                            handle_key_event(record, &mut self.surrogate_buffer)
                        }
                        InputRecord::MouseEvent(record) => {
                            let mouse_event =
                                handle_mouse_event(record, &self.mouse_buttons_pressed);
                            self.mouse_buttons_pressed = MouseButtonsPressed {
                                left: record.button_state.left_button(),
                                right: record.button_state.right_button(),
                                middle: record.button_state.middle_button(),
                            };

                            mouse_event
                        }
                        InputRecord::WindowBufferSizeEvent(record) => {
                            // windows starts counting at 0, unix at 1, add one to replicate unix
                            // behaviour.
                            Some(Event::Resize(
                                (record.size.x as i32 + 1) as u16,
                                (record.size.y as i32 + 1) as u16,
                            ))
                        }
                        InputRecord::FocusEvent(record) => {
                            let event = if record.set_focus {
                                Event::FocusGained
                            } else {
                                Event::FocusLost
                            };
                            Some(event)
                        }
                        _ => None,
                    };

                    if let Some(event) = event {
                        return Ok(Some(InternalEvent::Event(event)));
                    }
                }
            }

            if poll_timeout.elapsed() {
                return Ok(None);
            }
        }
    }

    #[cfg(feature = "event-stream")]
    fn waker(&self) -> Waker {
        self.poll.waker()
    }
}

/// Input that's ready to become an event.
#[cfg(feature = "unknown-sequences")]
enum Input {
    Key(KeyEventRecord),
    Sequence(Sequence),
}

/// Puts the terminal's escape sequences back together. The console passes on the ones it doesn't
/// know, such as replies to queries, as one key press per character, without a virtual key.
#[cfg(feature = "unknown-sequences")]
#[derive(Default)]
struct Sequences {
    collector: Collector,
    /// The records of the sequence so far, in case it turns out not to be one.
    held: Vec<KeyEventRecord>,
    ready: VecDeque<Input>,
}

#[cfg(feature = "unknown-sequences")]
impl Sequences {
    fn push(&mut self, record: KeyEventRecord) {
        let from_terminal = record.virtual_key_code == 0 && record.virtual_scan_code == 0;
        if !from_terminal {
            // A key, which can't be in the middle of a sequence.
            self.release();
            self.ready.push_back(Input::Key(record));
            return;
        }
        if self.held.is_empty() && !(record.key_down && record.u_char == 0x1B) {
            self.ready.push_back(Input::Key(record));
            return;
        }

        let (key_down, unit, count) = (record.key_down, record.u_char, record.repeat_count);
        self.held.push(record);
        // Pasted characters also have a release each.
        for _ in 0..if key_down { count.max(1) } else { 0 } {
            match self.collector.push(unit) {
                Collected::Pending => {}
                Collected::Complete(sequence) => {
                    self.held.clear();
                    self.ready.push_back(Input::Sequence(sequence));
                    return;
                }
                Collected::Rejected => {
                    // The last Escape may start another sequence.
                    let last = self
                        .held
                        .iter()
                        .rposition(|r| r.key_down && r.u_char == 0x1B);
                    let rest = self.held.split_off(last.unwrap_or(0).max(1));
                    self.release();
                    rest.into_iter().for_each(|record| self.push(record));
                    return;
                }
            }
        }
    }

    /// A lone Escape with nothing after it is the key.
    fn end_of_input(&mut self) {
        if self.held.len() == 1 {
            self.release();
        }
    }

    /// Gives up on the sequence so far and passes it on as the keys it arrived as.
    fn release(&mut self) {
        self.collector.clear();
        self.ready.extend(self.held.drain(..).map(Input::Key));
    }
}
