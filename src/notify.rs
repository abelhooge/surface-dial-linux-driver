use std::process::Command;

use notify_rust::{Hint, Notification, NotificationHandle, Timeout};

use crate::error::Result;
use crate::sensitivity::Sensitivity;

pub struct SensitivityNotifier {
    handle: Option<NotificationHandle>,
}

impl SensitivityNotifier {
    pub fn new() -> Self {
        Self { handle: None }
    }

    pub fn show(&mut self, sensitivity: Sensitivity) -> Result<()> {
        let text = sensitivity_text(sensitivity);
        // KDE notifications can collapse/suppress rapid replacement updates.
        // Plasma's OSD text path is more reliable for a repeatedly-updated
        // sensitivity readout, so try it first.
        if show_kde_osd(&text) {
            return Ok(());
        }

        // Non-KDE fallback. Replacement by notification id prevents stacking
        // many sensitivity notifications.
        let mut notification = Notification::new();
        notification
            .appname("surface-dial-renewed")
            .summary(&format!(
                "Surface Dial sensitivity: {}",
                sensitivity.level()
            ))
            .body(&text)
            .icon("input-mouse")
            .hint(Hint::Transient(true))
            .hint(Hint::Category("device".to_string()))
            .hint(Hint::CustomInt(
                "value".to_string(),
                sensitivity.percent().clamp(0, 100),
            ))
            .timeout(Timeout::Milliseconds(1_800));

        if let Some(handle) = &self.handle {
            notification.id(handle.id());
        }

        self.handle = Some(notification.show()?);
        Ok(())
    }
}

fn show_kde_osd(text: &str) -> bool {
    // Shelling out keeps the dependency set simple. A future direct D-Bus
    // backend would avoid qdbus locale warnings in journal output.
    Command::new("qdbus6")
        .args([
            "org.kde.plasmashell",
            "/org/kde/osdService",
            "org.kde.osdService.showText",
            "input-mouse",
            text,
        ])
        .status()
        .is_ok_and(|status| status.success())
}

fn sensitivity_text(sensitivity: Sensitivity) -> String {
    format!(
        "Surface Dial sensitivity {}/{}",
        sensitivity.level(),
        Sensitivity::MAX
    )
}
