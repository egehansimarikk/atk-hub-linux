//! Text for passive status displays (the tray menu). Built from an already
//! read [`Snapshot`] only: nothing here can reach the device.

use crate::backend::Snapshot;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSummary {
    /// "VXE R1SE+" or a fallback
    pub device: String,
    /// "Pil %65" / "Pil bilinmiyor"
    pub battery: String,
    /// "Son okuma 12:34:56" (the caller supplies the stamp of that read)
    pub last_read: String,
    pub online: bool,
    /// 0-based
    pub active_profile: Option<u8>,
}

pub fn device_summary(s: &Snapshot, read_stamp: &str) -> DeviceSummary {
    let device = s.model.clone().unwrap_or_else(|| "R1 SE+".to_string());
    let battery = match s.battery {
        Some(b) => format!("Pil %{}{}", b.level, if b.charging != 0 { " (şarjda)" } else { "" }),
        None => "Pil bilinmiyor".to_string(),
    };
    DeviceSummary {
        device,
        battery,
        last_read: format!("Son okuma {read_stamp}"),
        online: s.online == Some(true),
        active_profile: s.profile,
    }
}
