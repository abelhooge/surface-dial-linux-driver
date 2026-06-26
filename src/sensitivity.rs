#[derive(Debug, Clone, Copy)]
pub struct Sensitivity {
    level: i32,
}

impl Default for Sensitivity {
    fn default() -> Self {
        Self { level: 7 }
    }
}

impl Sensitivity {
    pub const MIN: i32 = 1;
    pub const MAX: i32 = 32;

    pub fn level(self) -> i32 {
        self.level
    }

    pub fn percent(self) -> i32 {
        ((self.level - Self::MIN) * 100) / (Self::MAX - Self::MIN)
    }

    pub fn adjust(&mut self, direction: i32) -> bool {
        let old = self.level;
        self.level = (self.level + direction).clamp(Self::MIN, Self::MAX);
        old != self.level
    }

    pub fn multitouch_milli_pixels(self) -> i32 {
        // Milli-pixels allow fractional scaling at low levels while the main
        // gesture code still writes integer evdev coordinates.
        500 + (self.level - Self::MIN) * 250
    }

    pub fn wheel_ticks(self) -> i32 {
        if self.level >= 8 {
            2
        } else {
            1
        }
    }
}
