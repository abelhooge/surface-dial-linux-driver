use hidapi::{HidApi, HidDevice};

const SURFACE_DIAL_VENDOR_ID: u16 = 0x045e;
const SURFACE_DIAL_PRODUCT_ID: u16 = 0x091b;

pub struct Haptics {
    device: Option<DialHid>,
}

impl Haptics {
    pub fn new() -> Self {
        Self { device: None }
    }

    pub fn reconnect(&mut self) {
        // HID raw is separate from evdev. Treat it as optional: lack of hidraw
        // permission should not break scrolling.
        if self.device.is_some() {
            return;
        }

        self.device = match DialHid::open() {
            Ok(device) => Some(device),
            Err(err) => {
                eprintln!("surface-dial-renewed: haptics unavailable: {err}");
                None
            }
        };
    }

    pub fn disconnect(&mut self) {
        self.device = None;
    }

    pub fn buzz(&mut self, repeat: u8) {
        let Some(device) = &self.device else {
            return;
        };

        // If the Bluetooth HID handle went stale, drop it. The next Dial
        // reconnect event will try to reopen haptics.
        if let Err(err) = device.buzz(repeat) {
            eprintln!("surface-dial-renewed: haptics failed: {err}");
            self.device = None;
        }
    }
}

struct DialHid {
    // Keep HidApi alive for at least as long as HidDevice. Some hidapi backends
    // tie device lifetime to the owning API context.
    device: HidDevice,
    _api: HidApi,
}

impl DialHid {
    fn open() -> Result<Self, hidapi::HidError> {
        let api = HidApi::new()?;
        let device = api.open(SURFACE_DIAL_VENDOR_ID, SURFACE_DIAL_PRODUCT_ID)?;
        Ok(Self { device, _api: api })
    }

    fn buzz(&self, repeat: u8) -> Result<(), hidapi::HidError> {
        // Manual haptic trigger report, ported from the old driver. We only use
        // this for selector entry and level changes.
        let buf = [
            0x01,   // Report ID
            repeat, // RepeatCount
            0x03,   // ManualTrigger
            0x00,   // RetriggerPeriod low byte
            0x00,   // RetriggerPeriod high byte
        ];
        self.device.write(&buf)?;
        Ok(())
    }
}
