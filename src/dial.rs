use std::fs;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use evdev_rs::enums::{EventCode, EventType, EV_KEY, EV_REL};
use evdev_rs::{InputEvent, ReadFlag};

use crate::error::{Error, Result};

const MULTI_AXIS_NAME: &str = r#""Surface Dial System Multi Axis""#;

#[derive(Debug)]
pub struct DialEvent {
    pub kind: DialEventKind,
}

#[derive(Debug)]
pub enum DialEventKind {
    Connected,
    Disconnected,
    Ignored,
    ButtonPress,
    ButtonRelease,
    ButtonLongPress,
    Rotate(i32),
}

enum RawDialEvent {
    Connected,
    Disconnected,
    Input(InputEvent),
}

pub struct DialReader {
    rx: mpsc::Receiver<RawDialEvent>,
    long_press_timeout: Duration,
    // Long-press is not used by the current UX, but keeping the detection here
    // leaves room for a future mode/menu without complicating the main loop.
    long_press_deadline: Option<Instant>,
}

impl DialReader {
    pub fn spawn(long_press_timeout: Duration) -> Result<Self> {
        let (tx, rx) = mpsc::channel();

        std::thread::Builder::new()
            .name("dial-input".to_string())
            .spawn(move || {
                if let Err(err) = input_worker(tx) {
                    eprintln!("surface-dial-renewed: input worker stopped: {err}");
                }
            })?;

        Ok(Self {
            rx,
            long_press_timeout,
            long_press_deadline: None,
        })
    }

    pub fn next_event(&mut self, idle_timeout: Option<Duration>) -> Result<Option<DialEvent>> {
        let timeout = self.next_timeout(idle_timeout);

        let raw = match timeout {
            Some(timeout) => match self.rx.recv_timeout(timeout) {
                Ok(raw) => raw,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.long_press_due() {
                        self.long_press_deadline = None;
                        return Ok(Some(DialEvent {
                            kind: DialEventKind::ButtonLongPress,
                        }));
                    }

                    return Ok(None);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::UnexpectedEvent(
                        "input worker disconnected".to_string(),
                    ));
                }
            },
            None => self
                .rx
                .recv()
                .map_err(|_| Error::UnexpectedEvent("input worker disconnected".to_string()))?,
        };

        let event = match raw {
            RawDialEvent::Connected => DialEvent {
                kind: DialEventKind::Connected,
            },
            RawDialEvent::Disconnected => DialEvent {
                kind: DialEventKind::Disconnected,
            },
            RawDialEvent::Input(input) => decode_input(input)?,
        };

        match event.kind {
            DialEventKind::ButtonPress => {
                self.long_press_deadline = Some(Instant::now() + self.long_press_timeout);
            }
            DialEventKind::ButtonRelease | DialEventKind::Rotate(_) => {
                self.long_press_deadline = None;
            }
            _ => {}
        }

        Ok(Some(event))
    }

    fn next_timeout(&self, idle_timeout: Option<Duration>) -> Option<Duration> {
        let long_press_timeout = self
            .long_press_deadline
            .map(|deadline| deadline.saturating_duration_since(Instant::now()));

        match (idle_timeout, long_press_timeout) {
            (Some(idle), Some(long_press)) => Some(idle.min(long_press)),
            (Some(idle), None) => Some(idle),
            (None, Some(long_press)) => Some(long_press),
            (None, None) => None,
        }
    }

    fn long_press_due(&self) -> bool {
        self.long_press_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }
}

fn input_worker(tx: mpsc::Sender<RawDialEvent>) -> std::io::Result<()> {
    loop {
        // First handle already-connected Dials. Bluetooth reconnects can create
        // new event node numbers, so each outer loop does a fresh udev scan.
        match find_existing_device() {
            Ok(Some(device)) => {
                if let Err(err) = read_device(device, &tx) {
                    eprintln!("surface-dial-renewed: input read failed: {err}");
                    let _ = tx.send(RawDialEvent::Disconnected);
                    std::thread::sleep(Duration::from_millis(250));
                }
                continue;
            }
            Ok(None) => {}
            Err(err) => {
                eprintln!("surface-dial-renewed: input scan failed: {err}");
                std::thread::sleep(Duration::from_millis(250));
            }
        }

        // If there is no current Dial, block on udev add events and immediately
        // read the first matching device. Errors are logged and retried so a
        // transient Bluetooth/udev issue does not kill the daemon.
        if let Err(err) = wait_for_added_device(&tx) {
            eprintln!("surface-dial-renewed: input monitor failed: {err}");
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

fn find_existing_device() -> std::io::Result<Option<evdev_rs::Device>> {
    let mut enumerator = udev::Enumerator::new()?;
    enumerator.match_subsystem("input")?;

    for device in enumerator.scan_devices()? {
        if let Some(device) = udev_to_evdev(&device)? {
            return Ok(Some(device));
        }
    }

    Ok(None)
}

fn wait_for_added_device(tx: &mpsc::Sender<RawDialEvent>) -> std::io::Result<()> {
    let mut socket = udev::MonitorBuilder::new()?
        .match_subsystem("input")?
        .listen()?;

    loop {
        let Some(event) = socket.next() else {
            std::thread::sleep(Duration::from_millis(25));
            continue;
        };

        if !matches!(event.event_type(), udev::EventType::Add) {
            continue;
        }

        let Some(device) = udev_to_evdev(&event.device())? else {
            continue;
        };

        read_device(device, tx)?;
        return Ok(());
    }
}

fn udev_to_evdev(device: &udev::Device) -> std::io::Result<Option<evdev_rs::Device>> {
    let Some(devnode) = device.devnode() else {
        return Ok(None);
    };

    let Some(parent) = device.parent() else {
        return Ok(None);
    };

    // The /dev/input/eventXX node itself is a child. The readable device name
    // lives on its parent input device.
    let name = parent
        .property_value("NAME")
        .unwrap_or_else(|| std::ffi::OsStr::new(""))
        .to_string_lossy();

    if name != MULTI_AXIS_NAME {
        return Ok(None);
    }

    let file = fs::File::open(devnode)?;
    evdev_rs::Device::new_from_fd(file).map(Some)
}

fn read_device(device: evdev_rs::Device, tx: &mpsc::Sender<RawDialEvent>) -> std::io::Result<()> {
    let _ = tx.send(RawDialEvent::Connected);

    loop {
        match device.next_event(ReadFlag::BLOCKING) {
            Ok((_status, event)) => {
                let _ = tx.send(RawDialEvent::Input(event));
            }
            // ENODEV means the Bluetooth input device disappeared.
            Err(err) if err.raw_os_error() == Some(19) => break,
            Err(err) => return Err(err),
        }
    }

    let _ = tx.send(RawDialEvent::Disconnected);
    Ok(())
}

fn decode_input(input: InputEvent) -> Result<DialEvent> {
    // Keep the public event surface deliberately small: BTN_0 is the button,
    // REL_DIAL is rotation, SYN/MSC framing is noise for this driver.
    let kind = match input.event_type {
        EventType::EV_SYN | EventType::EV_MSC => DialEventKind::Ignored,
        EventType::EV_KEY => match input.event_code {
            EventCode::EV_KEY(EV_KEY::BTN_0) => match input.value {
                0 => DialEventKind::ButtonRelease,
                1 => DialEventKind::ButtonPress,
                _ => return Err(Error::UnexpectedEvent(format!("{input:?}"))),
            },
            _ => DialEventKind::Ignored,
        },
        EventType::EV_REL => match input.event_code {
            EventCode::EV_REL(EV_REL::REL_DIAL) => DialEventKind::Rotate(input.value),
            _ => DialEventKind::Ignored,
        },
        _ => DialEventKind::Ignored,
    };

    Ok(DialEvent { kind })
}
