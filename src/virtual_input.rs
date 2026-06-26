use std::io;

use evdev_rs::enums::*;
use evdev_rs::{AbsInfo, Device, InputEvent, TimeVal, UInputDevice};

use crate::error::Result;

pub const MT_BASELINE: i32 = 10_000;
pub const MT_RECENTER_THRESHOLD: i32 = MT_BASELINE / 2;

// The touchpad coordinate space is synthetic. Large enough coordinates make
// long scrolls possible; recentering in main.rs prevents limit exhaustion.
const TOUCHPAD_MAX: i32 = MT_BASELINE * 2;
const SLOT_0_TRACKING_ID: i32 = 10;
const SLOT_1_TRACKING_ID: i32 = 11;
const FINGER_GAP: i32 = MT_BASELINE / 4;
const TOUCH_PRESSURE: i32 = 30;
const TOUCH_MAJOR: i32 = 700;
const TOOL_WIDTH: i32 = 4;
const HI_RES_WHEEL_STEP: i32 = 120;

pub struct VirtualInput {
    wheel: UInputDevice,
    touchpad: UInputDevice,
}

#[derive(Debug, Clone, Copy)]
pub enum WheelDirection {
    Up,
    Down,
}

impl VirtualInput {
    pub fn new() -> Result<Self> {
        let wheel = create_wheel_device()?;
        let touchpad = create_touchpad_device()?;

        // Give udev/libinput a brief chance to notice the new virtual devices
        // before the first synthetic event is written.
        std::thread::sleep(std::time::Duration::from_millis(250));

        Ok(Self { wheel, touchpad })
    }

    pub fn wheel_step(&mut self, direction: WheelDirection) -> Result<()> {
        let value = match direction {
            WheelDirection::Up => 1,
            WheelDirection::Down => -1,
        };

        self.wheel
            .write_event(&event_rel(EV_REL::REL_WHEEL, value))?;
        self.wheel.write_event(&event_rel(
            EV_REL::REL_WHEEL_HI_RES,
            value * HI_RES_WHEEL_STEP,
        ))?;
        self.wheel_syn()?;
        Ok(())
    }

    pub fn multitouch_start(&mut self) -> Result<()> {
        // Type-B multitouch start: create slot 0, report one-finger state, then
        // create slot 1 and switch to two-finger state. This shape mirrors a
        // real touchpad closely enough for libinput to classify it as scrolling.
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_SLOT, 0))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_TRACKING_ID, SLOT_0_TRACKING_ID))?;
        self.touchpad.write_event(&event_abs(
            EV_ABS::ABS_MT_POSITION_X,
            MT_BASELINE - FINGER_GAP,
        ))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_POSITION_Y, MT_BASELINE))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_PRESSURE, TOUCH_PRESSURE))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_TOUCH_MAJOR, TOUCH_MAJOR))?;
        self.touchpad
            .write_event(&event_key(EV_KEY::BTN_TOUCH, 1))?;
        self.touchpad
            .write_event(&event_key(EV_KEY::BTN_TOOL_FINGER, 1))?;
        self.touchpad
            .write_event(&event_key(EV_KEY::BTN_TOOL_DOUBLETAP, 1))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_X, MT_BASELINE - FINGER_GAP))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_Y, MT_BASELINE))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_PRESSURE, TOUCH_PRESSURE))?;
        self.touch_syn()?;

        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_SLOT, 1))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_TRACKING_ID, SLOT_1_TRACKING_ID))?;
        self.touchpad.write_event(&event_abs(
            EV_ABS::ABS_MT_POSITION_X,
            MT_BASELINE + FINGER_GAP,
        ))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_POSITION_Y, MT_BASELINE))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_PRESSURE, TOUCH_PRESSURE))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_TOUCH_MAJOR, TOUCH_MAJOR))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_TOOL_WIDTH, TOOL_WIDTH))?;
        self.touchpad
            .write_event(&event_key(EV_KEY::BTN_TOOL_FINGER, 0))?;
        self.touchpad
            .write_event(&event_key(EV_KEY::BTN_TOOL_DOUBLETAP, 1))?;
        self.touch_syn()?;

        Ok(())
    }

    pub fn multitouch_move(&mut self, y_delta: i32) -> Result<()> {
        let y = (MT_BASELINE + y_delta).clamp(1, TOUCHPAD_MAX - 1);

        self.write_multitouch_y(y)?;
        self.touch_syn()?;

        Ok(())
    }

    pub fn multitouch_settle(&mut self, y_delta: i32) -> Result<()> {
        // A final stationary frame before lift-off reduces accidental flicking
        // or coasting at the end of a synthetic scroll gesture.
        let y = (MT_BASELINE + y_delta).clamp(1, TOUCHPAD_MAX - 1);

        self.write_multitouch_y(y)?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_PRESSURE, TOUCH_PRESSURE))?;
        self.touch_syn()?;

        Ok(())
    }

    fn write_multitouch_y(&mut self, y: i32) -> Result<()> {
        // Move both virtual fingers together. For two-finger scrolling, libinput
        // cares about the gesture movement, not about preserving a changing
        // distance between fingers.
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_SLOT, 0))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_POSITION_Y, y))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_SLOT, 1))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_POSITION_Y, y))?;
        self.touchpad.write_event(&event_abs(EV_ABS::ABS_Y, y))?;
        Ok(())
    }

    pub fn multitouch_end(&mut self) -> Result<()> {
        // End both tracking IDs and clear touch/tool state. If this is skipped
        // because the process is killed, the uinput device disappearing should
        // still clear the state in the compositor.
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_SLOT, 0))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_TRACKING_ID, -1))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_SLOT, 1))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_MT_TRACKING_ID, -1))?;
        self.touchpad
            .write_event(&event_key(EV_KEY::BTN_TOUCH, 0))?;
        self.touchpad
            .write_event(&event_key(EV_KEY::BTN_TOOL_FINGER, 0))?;
        self.touchpad
            .write_event(&event_key(EV_KEY::BTN_TOOL_DOUBLETAP, 0))?;
        self.touchpad
            .write_event(&event_key(EV_KEY::BTN_TOOL_TRIPLETAP, 0))?;
        self.touchpad
            .write_event(&event_key(EV_KEY::BTN_TOOL_QUADTAP, 0))?;
        self.touchpad
            .write_event(&event_abs(EV_ABS::ABS_PRESSURE, 0))?;
        self.touch_syn()?;

        Ok(())
    }

    fn wheel_syn(&mut self) -> io::Result<()> {
        self.wheel.write_event(&event_syn())
    }

    fn touch_syn(&mut self) -> io::Result<()> {
        self.touchpad.write_event(&event_syn())
    }
}

fn create_wheel_device() -> io::Result<UInputDevice> {
    let device = Device::new().expect("evdev device allocation failed");
    device.set_name("Surface Dial Renewed Wheel");

    device.enable(&EventType::EV_SYN)?;
    device.enable(&EventCode::EV_SYN(EV_SYN::SYN_REPORT))?;
    device.enable(&EventType::EV_REL)?;
    device.enable(&EventCode::EV_REL(EV_REL::REL_WHEEL))?;
    device.enable(&EventCode::EV_REL(EV_REL::REL_WHEEL_HI_RES))?;

    UInputDevice::create_from_device(&device)
}

fn create_touchpad_device() -> io::Result<UInputDevice> {
    let device = Device::new().expect("evdev device allocation failed");
    device.set_name("Surface Dial Renewed Touchpad");

    device.enable(&InputProp::INPUT_PROP_POINTER)?;
    // Do not advertise BUTTONPAD or BTN_LEFT. Those made very short gestures
    // easier for the desktop stack to treat as tap/click behavior.

    device.enable(&EventType::EV_SYN)?;
    device.enable(&EventCode::EV_SYN(EV_SYN::SYN_REPORT))?;

    device.enable(&EventType::EV_KEY)?;
    device.enable(&EventCode::EV_KEY(EV_KEY::BTN_TOUCH))?;
    device.enable(&EventCode::EV_KEY(EV_KEY::BTN_TOOL_FINGER))?;
    device.enable(&EventCode::EV_KEY(EV_KEY::BTN_TOOL_DOUBLETAP))?;
    device.enable(&EventCode::EV_KEY(EV_KEY::BTN_TOOL_TRIPLETAP))?;
    device.enable(&EventCode::EV_KEY(EV_KEY::BTN_TOOL_QUADTAP))?;

    device.enable(&EventType::EV_ABS)?;
    enable_abs(&device, EV_ABS::ABS_X, 0, TOUCHPAD_MAX, MT_BASELINE)?;
    enable_abs(&device, EV_ABS::ABS_Y, 0, TOUCHPAD_MAX, MT_BASELINE)?;
    enable_abs(&device, EV_ABS::ABS_PRESSURE, 0, 255, 0)?;
    enable_abs(&device, EV_ABS::ABS_TOOL_WIDTH, 0, 15, 0)?;
    enable_abs(&device, EV_ABS::ABS_MT_SLOT, 0, 4, 0)?;
    enable_abs(&device, EV_ABS::ABS_MT_TOUCH_MAJOR, 0, 2_500, 0)?;
    enable_abs(&device, EV_ABS::ABS_MT_TRACKING_ID, 0, 65535, 0)?;
    enable_abs(
        &device,
        EV_ABS::ABS_MT_POSITION_X,
        0,
        TOUCHPAD_MAX,
        MT_BASELINE,
    )?;
    enable_abs(
        &device,
        EV_ABS::ABS_MT_POSITION_Y,
        0,
        TOUCHPAD_MAX,
        MT_BASELINE,
    )?;
    enable_abs(&device, EV_ABS::ABS_MT_PRESSURE, 0, 255, 0)?;

    UInputDevice::create_from_device(&device)
}

fn enable_abs(
    device: &Device,
    code: EV_ABS,
    minimum: i32,
    maximum: i32,
    value: i32,
) -> io::Result<()> {
    // Resolution affects how libinput interprets physical movement. Keep this
    // consistent across axes unless the gesture scaling is retuned deliberately.
    device.enable_event_code(
        &EventCode::EV_ABS(code),
        Some(&AbsInfo {
            value,
            minimum,
            maximum,
            fuzz: 0,
            flat: 0,
            resolution: 32,
        }),
    )
}

fn event_syn() -> InputEvent {
    InputEvent {
        time: TimeVal::new(0, 0),
        event_code: EventCode::EV_SYN(EV_SYN::SYN_REPORT),
        event_type: EventType::EV_SYN,
        value: 0,
    }
}

fn event_key(code: EV_KEY, value: i32) -> InputEvent {
    InputEvent {
        time: TimeVal::new(0, 0),
        event_code: EventCode::EV_KEY(code),
        event_type: EventType::EV_KEY,
        value,
    }
}

fn event_rel(code: EV_REL, value: i32) -> InputEvent {
    InputEvent {
        time: TimeVal::new(0, 0),
        event_code: EventCode::EV_REL(code),
        event_type: EventType::EV_REL,
        value,
    }
}

fn event_abs(code: EV_ABS, value: i32) -> InputEvent {
    InputEvent {
        time: TimeVal::new(0, 0),
        event_code: EventCode::EV_ABS(code),
        event_type: EventType::EV_ABS,
        value,
    }
}
