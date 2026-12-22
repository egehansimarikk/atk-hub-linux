//! Sensor identification and DPI byte encodings (PROTOCOL.md §1.2, §5.2).

use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sensor {
    Paw3395Se,
    Core26k,
    Unknown,
}

impl Sensor {
    pub fn name(self) -> &'static str {
        match self {
            Sensor::Paw3395Se => "PAW3395SE",
            Sensor::Core26k => "CORE26K",
            Sensor::Unknown => "Unknown",
        }
    }

    /// (min, max, step) DPI that the encoder can represent.
    pub fn dpi_range(self) -> (u32, u32, u32) {
        match self {
            Sensor::Paw3395Se => (50, 18000, 50), // doubled table entries end at 18000
            Sensor::Core26k => (50, 26000, 50),
            Sensor::Unknown => (50, 18000, 50),
        }
    }
}

/// CID/MID -> (sensor, model name), from the R1 SE+ entries of
/// CompxFiltersCustomMap in ATK HUB v3.2.37.
pub fn sensor_for(cid: u8, mid: u8) -> (Sensor, &'static str) {
    match (cid, mid) {
        (2, 31) | (2, 32) | (2, 116) => (Sensor::Paw3395Se, "VXE R1SE+"),
        (2, 130) => (Sensor::Paw3395Se, "VXE R1SE+ Silent"),
        (2, 136) => (Sensor::Core26k, "VXE R1SE+"),
        (2, 137) => (Sensor::Core26k, "VXE R1SE+ Silent"),
        _ => (Sensor::Unknown, "Unknown model"),
    }
}

/// (raw byte, dpi, doubled dpi or 0)
fn table() -> &'static [(u8, u32, u32)] {
    static T: OnceLock<Vec<(u8, u32, u32)>> = OnceLock::new();
    T.get_or_init(|| {
        include_str!("../data/PAW3395SE_DPI_TABLE.csv")
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .filter_map(|l| {
                let f: Vec<&str> = l.split(',').collect();
                Some((f.first()?.parse().ok()?, f.get(1)?.parse().ok()?, f.get(2)?.parse().ok()?))
            })
            .collect()
    })
}

/// he(): raw (x, y, ex) -> (x_dpi, y_dpi)
pub fn decode(sensor: Sensor, x: u8, y: u8, ex: u8) -> Option<(u32, u32)> {
    match sensor {
        Sensor::Paw3395Se => {
            // le(): doubled flags x = ex&0x02, y = ex&0x20; table miss => 18000
            let look = |raw: u8, dbl: bool| {
                table()
                    .iter()
                    .find(|e| e.0 == raw)
                    .map(|e| if dbl { e.2 } else { e.1 })
                    .filter(|&v| v != 0)
                    .unwrap_or(18000)
            };
            Some((look(x, ex & 0x02 != 0), look(y, ex & 0x20 != 0)))
        }
        Sensor::Core26k => {
            let ex = ex as u32;
            let xv = (1 + (x as u32 | (((ex & 0x0C) >> 2) << 8)))
                * if ex & 0x02 != 0 { 100 } else { 50 }
                * if ex & 0x01 != 0 { 2 } else { 1 };
            let yv = (1 + (y as u32 | (((ex & 0xC0) >> 6) << 8)))
                * if ex & 0x20 != 0 { 100 } else { 50 }
                * if ex & 0x10 != 0 { 2 } else { 1 };
            Some((xv, yv))
        }
        Sensor::Unknown => None,
    }
}

/// Mirrors ce()'s rounding: nearest 50, and above 10000 force a multiple of 100.
pub fn snap(sensor: Sensor, dpi: u32) -> u32 {
    let (min, max, _) = sensor.dpi_range();
    let mut s = (dpi.clamp(min, max) as f64 / 50.0).round() as u32 * 50;
    if sensor == Sensor::Paw3395Se && s > 10000 && !s.is_multiple_of(100) {
        s += 50;
    }
    s.min(max)
}

/// True when `dpi` is a value this sensor can store *exactly*: inside the
/// sensor's range, on its step grid, present in its encoding table, and
/// decoding back to the same number. Used to validate imported profiles
/// strictly instead of silently snapping.
pub fn is_exact(sensor: Sensor, dpi: u32) -> bool {
    if sensor == Sensor::Unknown {
        return false;
    }
    let (min, max, _) = sensor.dpi_range();
    if !(min..=max).contains(&dpi) || snap(sensor, dpi) != dpi {
        return false;
    }
    encode(sensor, dpi, dpi).and_then(|(x, y, ex)| decode(sensor, x, y, ex)) == Some((dpi, dpi))
}

/// me(): (x_dpi, y_dpi) -> raw (x, y, ex). Used only by the dry-run planner.
pub fn encode(sensor: Sensor, x_dpi: u32, y_dpi: u32) -> Option<(u8, u8, u8)> {
    match sensor {
        Sensor::Paw3395Se => {
            let (sx, sy) = (snap(sensor, x_dpi), snap(sensor, y_dpi));
            let find = |s: u32| table().iter().find(|e| e.1 == s || e.2 == s).map(|e| e.0);
            let ex = (if sy > 10000 { 0x20 } else { 0 }) | (if sx > 10000 { 0x02 } else { 0 });
            Some((find(sx)?, find(sy)?, ex))
        }
        Sensor::Core26k => {
            let s = snap(sensor, x_dpi) / 50 - 1;
            let a = snap(sensor, y_dpi) / 50 - 1;
            let ex = ((s >> 8) & 3) << 2 | ((a >> 8) & 3) << 6;
            Some(((s & 0xFF) as u8, (a & 0xFF) as u8, ex as u8))
        }
        Sensor::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_capture_slots_decode() {
        // probe.log: slot1 10 12 00 -> 700 x 800, slot2 20 20 00 -> 1400 x 1400
        assert_eq!(decode(Sensor::Paw3395Se, 0x10, 0x12, 0), Some((700, 800)));
        assert_eq!(decode(Sensor::Paw3395Se, 0x20, 0x20, 0), Some((1400, 1400)));
    }

    #[test]
    fn paw3395se_roundtrip_all_values() {
        for dpi in (50..=18000).step_by(50) {
            let s = snap(Sensor::Paw3395Se, dpi);
            let Some((x, y, ex)) = encode(Sensor::Paw3395Se, s, s) else { panic!("not encodable: {dpi} -> {s}") };
            assert_eq!(decode(Sensor::Paw3395Se, x, y, ex), Some((s, s)), "dpi {dpi}");
        }
    }

    #[test]
    fn core26k_roundtrip() {
        for dpi in [50, 800, 1600, 12800, 25600] {
            let (x, y, ex) = encode(Sensor::Core26k, dpi, dpi).unwrap();
            assert_eq!(decode(Sensor::Core26k, x, y, ex), Some((dpi, dpi)));
        }
    }
}
