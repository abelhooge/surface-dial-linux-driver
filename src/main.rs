mod dial;
mod error;
mod haptics;
mod notify;
mod sensitivity;
mod virtual_input;

use std::time::{Duration, Instant};

use dial::{DialEvent, DialEventKind, DialReader};
use error::Result;
use haptics::Haptics;
use notify::SensitivityNotifier;
use sensitivity::Sensitivity;
use virtual_input::{VirtualInput, WheelDirection};

const DEFAULT_MULTITOUCH_IDLE_TIMEOUT: Duration = Duration::from_millis(100);
const DEFAULT_MULTITOUCH_MAX_IDLE_TIMEOUT: Duration = Duration::from_millis(1_500);
const DEFAULT_MULTITOUCH_SETTLE_TIMEOUT: Duration = Duration::from_millis(80);
const DYNAMIC_IDLE_FAST_EVENT_MS: u128 = 80;
const DYNAMIC_IDLE_SLOW_EVENT_MS: u128 = 450;
const DYNAMIC_IDLE_RESET_MS: u128 = 2_500;
const SENSITIVITY_STEP_UNITS: i32 = 48;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum OutputMode {
    Multitouch,
    Wheel,
}

#[derive(Debug, Clone, Copy)]
struct DriverConfig {
    mode: OutputMode,
    multitouch_idle_timeout: Duration,
    multitouch_max_idle_timeout: Duration,
    multitouch_settle_timeout: Duration,
}

impl Default for DriverConfig {
    fn default() -> Self {
        Self {
            mode: OutputMode::Multitouch,
            multitouch_idle_timeout: DEFAULT_MULTITOUCH_IDLE_TIMEOUT,
            multitouch_max_idle_timeout: DEFAULT_MULTITOUCH_MAX_IDLE_TIMEOUT,
            multitouch_settle_timeout: DEFAULT_MULTITOUCH_SETTLE_TIMEOUT,
        }
    }
}

#[derive(Debug)]
struct DriverState {
    mode: OutputMode,
    sensitivity: Sensitivity,
    button_down: bool,
    adjusted_while_pressed: bool,
    sensitivity_accumulator: i32,
    // Active synthetic touchpad gesture state. These are kept in the main loop
    // so all uinput writes happen from one place and gesture cleanup is explicit.
    mt_active: bool,
    mt_position: i32,
    mt_remainder_milli: i32,
    mt_current_idle_timeout: Duration,
    mt_last_rotation_at: Option<Instant>,
}

impl DriverState {
    fn new(mode: OutputMode) -> Self {
        Self {
            mode,
            sensitivity: Sensitivity::default(),
            button_down: false,
            adjusted_while_pressed: false,
            sensitivity_accumulator: 0,
            mt_active: false,
            mt_position: 0,
            mt_remainder_milli: 0,
            mt_current_idle_timeout: DEFAULT_MULTITOUCH_IDLE_TIMEOUT,
            mt_last_rotation_at: None,
        }
    }
}

fn main() {
    if let Err(err) = run() {
        eprintln!("surface-dial-renewed: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let config = parse_config(std::env::args().skip(1));
    let mut state = DriverState::new(config.mode);
    // Input reading runs on a worker thread; output devices stay owned by the
    // main thread to avoid sharing uinput handles across threads.
    let mut dial = DialReader::spawn(Duration::from_millis(750))?;
    let mut output = VirtualInput::new()?;
    let mut notifier = SensitivityNotifier::new();
    let mut haptics = Haptics::new();

    eprintln!(
        "surface-dial-renewed: running in {:?} mode, mt_idle={}ms, mt_idle_max={}ms, mt_settle={}ms",
        config.mode,
        config.multitouch_idle_timeout.as_millis(),
        config.multitouch_max_idle_timeout.as_millis(),
        config.multitouch_settle_timeout.as_millis()
    );

    loop {
        // While a synthetic two-finger gesture is active, recv with a timeout.
        // Timeout means "the user stopped rotating", so the virtual fingers can
        // be lifted. The timeout is dynamic: normal/fast scrolling uses the old
        // driver's 100ms release behavior, while sparse precision movement can
        // stretch toward the configured maximum. The last rotation timestamp is
        // kept across gesture endings so slow events are not all treated as
        // unrelated first events.
        let timeout = if state.mt_active {
            Some(state.mt_current_idle_timeout)
        } else {
            None
        };

        match dial.next_event(timeout)? {
            Some(event) => handle_event(
                event,
                &mut state,
                &mut output,
                &mut notifier,
                &mut haptics,
                &config,
            )?,
            None => end_multitouch_if_active(&mut state, &mut output, &config)?,
        }
    }
}

fn handle_event(
    event: DialEvent,
    state: &mut DriverState,
    output: &mut VirtualInput,
    notifier: &mut SensitivityNotifier,
    haptics: &mut Haptics,
    config: &DriverConfig,
) -> Result<()> {
    match event.kind {
        DialEventKind::Connected => {
            eprintln!("surface-dial-renewed: dial connected");
            // Haptics are tied to the HID raw device, not the evdev input node,
            // so reconnect them when the input side confirms the Dial is back.
            haptics.reconnect();
        }
        DialEventKind::Disconnected => {
            end_multitouch_if_active(state, output, config)?;
            haptics.disconnect();
            eprintln!("surface-dial-renewed: dial disconnected");
        }
        DialEventKind::ButtonPress => {
            // Holding the button turns rotation into sensitivity adjustment. The
            // buzz is the tactile "selector entered" cue.
            state.button_down = true;
            state.adjusted_while_pressed = false;
            state.sensitivity_accumulator = 0;
            haptics.buzz(1);
        }
        DialEventKind::ButtonRelease => {
            state.button_down = false;
            state.adjusted_while_pressed = false;
            state.sensitivity_accumulator = 0;
        }
        DialEventKind::ButtonLongPress => {
            // The concept driver reserves long-press for future mode switching.
        }
        DialEventKind::Rotate(delta) => {
            if state.button_down {
                // Never scroll while the sensitivity selector is active. End a
                // pending touchpad gesture before showing the selector so the
                // desktop does not see overlapping scroll and adjustment input.
                end_multitouch_if_active(state, output, config)?;
                adjust_sensitivity(delta, state, notifier, haptics)?;
                return Ok(());
            }

            match state.mode {
                OutputMode::Multitouch => multitouch_scroll(delta, state, output, config)?,
                OutputMode::Wheel => wheel_scroll(delta, state, output)?,
            }
        }
        DialEventKind::Ignored => {}
    }

    Ok(())
}

fn adjust_sensitivity(
    delta: i32,
    state: &mut DriverState,
    notifier: &mut SensitivityNotifier,
    haptics: &mut Haptics,
) -> Result<()> {
    // The Dial emits many REL_DIAL events per visible detent. Accumulating raw
    // units makes the 1-32 selector controllable instead of changing a level for
    // every tiny event.
    state.sensitivity_accumulator = state.sensitivity_accumulator.saturating_add(delta);

    while state.sensitivity_accumulator.abs() >= SENSITIVITY_STEP_UNITS {
        let direction = state.sensitivity_accumulator.signum();
        state.sensitivity_accumulator -= direction * SENSITIVITY_STEP_UNITS;

        if state.sensitivity.adjust(direction) {
            notifier.show(state.sensitivity)?;
            haptics.buzz(1);
            eprintln!(
                "surface-dial-renewed: sensitivity level {}",
                state.sensitivity.level()
            );
            state.adjusted_while_pressed = true;
        }
    }

    Ok(())
}

fn multitouch_scroll(
    delta: i32,
    state: &mut DriverState,
    output: &mut VirtualInput,
    config: &DriverConfig,
) -> Result<()> {
    update_multitouch_idle_timeout(delta, state, config);

    if !state.mt_active {
        state.mt_position = 0;
        output.multitouch_start()?;
        state.mt_active = true;
    }

    // Sensitivity is expressed in milli-pixels so low sensitivity can preserve
    // fractional motion. A nonzero raw delta rounds away from zero; otherwise a
    // tiny slow rotation could be observed by evtest but never move the virtual
    // fingers enough to give libinput a chance to scroll.
    let scaled_delta = delta
        .saturating_mul(state.sensitivity.multitouch_milli_pixels())
        .saturating_add(state.mt_remainder_milli);
    let mut whole_delta = scaled_delta / 1_000;
    state.mt_remainder_milli = scaled_delta % 1_000;

    if whole_delta == 0 && scaled_delta != 0 {
        whole_delta = scaled_delta.signum();
        state.mt_remainder_milli = 0;
    }

    state.mt_position = state.mt_position.saturating_add(whole_delta);

    if state.mt_position.abs() > virtual_input::MT_RECENTER_THRESHOLD {
        // Long scrolls would eventually hit the virtual touchpad coordinate
        // limits. Recreate the two-finger contact near the baseline and keep
        // only the latest movement.
        output.multitouch_end()?;
        output.multitouch_start()?;
        state.mt_position = whole_delta;
        state.mt_remainder_milli = 0;
    }

    output.multitouch_move(state.mt_position)?;
    Ok(())
}

fn update_multitouch_idle_timeout(_delta: i32, state: &mut DriverState, config: &DriverConfig) {
    let now = Instant::now();
    let event_gap = state
        .mt_last_rotation_at
        .map(|last| now.saturating_duration_since(last));
    state.mt_last_rotation_at = Some(now);

    let Some(event_gap) = event_gap else {
        state.mt_current_idle_timeout = config.multitouch_idle_timeout;
        return;
    };

    let gap_ms = event_gap.as_millis();
    state.mt_current_idle_timeout = if gap_ms >= DYNAMIC_IDLE_RESET_MS {
        // A genuine pause should not make the first new scroll linger.
        config.multitouch_idle_timeout
    } else if gap_ms >= DYNAMIC_IDLE_SLOW_EVENT_MS {
        config.multitouch_max_idle_timeout
    } else if gap_ms <= DYNAMIC_IDLE_FAST_EVENT_MS {
        config.multitouch_idle_timeout
    } else {
        let fast = DYNAMIC_IDLE_FAST_EVENT_MS;
        let slow = DYNAMIC_IDLE_SLOW_EVENT_MS;
        let span = slow.saturating_sub(fast).max(1);
        let progress = gap_ms.saturating_sub(fast).min(span);
        let min_ms = config.multitouch_idle_timeout.as_millis();
        let max_ms = config.multitouch_max_idle_timeout.as_millis().max(min_ms);
        let dynamic_ms = min_ms + ((max_ms - min_ms) * progress) / span;
        Duration::from_millis(dynamic_ms as u64)
    };
}

fn wheel_scroll(delta: i32, state: &DriverState, output: &mut VirtualInput) -> Result<()> {
    let ticks = delta.abs().saturating_mul(state.sensitivity.wheel_ticks());
    let direction = if delta > 0 {
        WheelDirection::Up
    } else {
        WheelDirection::Down
    };

    for _ in 0..ticks.max(1) {
        output.wheel_step(direction)?;
    }

    Ok(())
}

fn end_multitouch_if_active(
    state: &mut DriverState,
    output: &mut VirtualInput,
    config: &DriverConfig,
) -> Result<()> {
    if state.mt_active {
        // Emit one stationary frame and wait briefly before lifting fingers.
        // This made libinput less likely to interpret the final delta as a
        // touchpad flick/coast.
        output.multitouch_settle(state.mt_position)?;
        std::thread::sleep(config.multitouch_settle_timeout);
        output.multitouch_end()?;
        state.mt_active = false;
        state.mt_position = 0;
        state.mt_remainder_milli = 0;
        state.mt_current_idle_timeout = config.multitouch_idle_timeout;
    }

    Ok(())
}

fn parse_config(args: impl Iterator<Item = String>) -> DriverConfig {
    let mut config = DriverConfig::default();
    let mut previous = String::new();

    for arg in args {
        if previous == "--mode" {
            config.mode = parse_mode_value(&arg);
        } else if previous == "--mt-idle-ms" {
            config.multitouch_idle_timeout = Duration::from_millis(parse_ms(&arg, "mt-idle-ms"));
        } else if previous == "--mt-idle-max-ms" {
            config.multitouch_max_idle_timeout =
                Duration::from_millis(parse_ms(&arg, "mt-idle-max-ms"));
        } else if previous == "--mt-settle-ms" {
            config.multitouch_settle_timeout =
                Duration::from_millis(parse_ms(&arg, "mt-settle-ms"));
        } else if let Some(value) = arg.strip_prefix("--mode=") {
            config.mode = parse_mode_value(value);
        } else if let Some(value) = arg.strip_prefix("--mt-idle-ms=") {
            config.multitouch_idle_timeout = Duration::from_millis(parse_ms(value, "mt-idle-ms"));
        } else if let Some(value) = arg.strip_prefix("--mt-idle-max-ms=") {
            config.multitouch_max_idle_timeout =
                Duration::from_millis(parse_ms(value, "mt-idle-max-ms"));
        } else if let Some(value) = arg.strip_prefix("--mt-settle-ms=") {
            config.multitouch_settle_timeout =
                Duration::from_millis(parse_ms(value, "mt-settle-ms"));
        }
        previous = arg;
    }

    config
}

fn parse_ms(value: &str, name: &str) -> u64 {
    match value.parse::<u64>() {
        Ok(ms) => ms,
        Err(_) => {
            eprintln!("surface-dial-renewed: invalid --{name} '{value}', using default");
            match name {
                "mt-idle-ms" => DEFAULT_MULTITOUCH_IDLE_TIMEOUT.as_millis() as u64,
                "mt-idle-max-ms" => DEFAULT_MULTITOUCH_MAX_IDLE_TIMEOUT.as_millis() as u64,
                "mt-settle-ms" => DEFAULT_MULTITOUCH_SETTLE_TIMEOUT.as_millis() as u64,
                _ => 0,
            }
        }
    }
}

fn parse_mode_value(value: &str) -> OutputMode {
    match value {
        "wheel" | "scroll" | "regular" => OutputMode::Wheel,
        "multitouch" | "mt" | "touchpad" => OutputMode::Multitouch,
        other => {
            eprintln!("surface-dial-renewed: unknown mode '{other}', using multitouch");
            OutputMode::Multitouch
        }
    }
}
