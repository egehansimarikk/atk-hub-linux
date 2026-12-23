//! Minimal HID report-descriptor parser: just enough to list top-level
//! collections (usage page / usage) and the byte length of every
//! input / output / feature report per report ID.

use std::collections::BTreeMap;

#[derive(Debug, Default, Clone, Copy)]
pub struct ReportLens {
    pub input_bits: u32,
    pub output_bits: u32,
    pub feature_bits: u32,
}

#[derive(Debug, Clone)]
pub struct Collection {
    pub usage_page: u32,
    pub usage: u32,
    /// report ID -> lengths (report ID 0 means "no report IDs used")
    pub reports: BTreeMap<u8, ReportLens>,
}

#[derive(Debug, Default, Clone, Copy)]
struct Globals {
    usage_page: u32,
    report_size: u32,
    report_count: u32,
    report_id: u8,
}

pub fn parse(desc: &[u8]) -> Vec<Collection> {
    let mut out: Vec<Collection> = Vec::new();
    let mut g = Globals::default();
    let mut stack: Vec<Globals> = Vec::new();
    let mut usages: Vec<u32> = Vec::new();
    let mut depth: u32 = 0;
    let mut i = 0usize;

    while i < desc.len() {
        let prefix = desc[i];
        if prefix == 0xFE {
            // long item: FE <size> <tag> <data...>
            let size = *desc.get(i + 1).unwrap_or(&0) as usize;
            i += 3 + size;
            continue;
        }
        let size = match prefix & 0x03 {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        let typ = (prefix >> 2) & 0x03;
        let tag = prefix >> 4;
        let mut val: u32 = 0;
        for k in 0..size {
            val |= (*desc.get(i + 1 + k).unwrap_or(&0) as u32) << (8 * k);
        }
        i += 1 + size;

        match typ {
            // Main
            0 => {
                let bits = g.report_size.saturating_mul(g.report_count);
                match tag {
                    0x8 | 0x9 | 0xB => {
                        if let Some(c) = out.last_mut() {
                            if depth > 0 {
                                let e = c.reports.entry(g.report_id).or_default();
                                match tag {
                                    0x8 => e.input_bits = e.input_bits.saturating_add(bits),
                                    0x9 => e.output_bits = e.output_bits.saturating_add(bits),
                                    _ => e.feature_bits = e.feature_bits.saturating_add(bits),
                                }
                            }
                        }
                    }
                    0xA => {
                        if depth == 0 {
                            let usage = usages.first().copied().unwrap_or(0);
                            // A 4-byte usage carries its own page in the high 16 bits.
                            let (page, u) = if usage > 0xFFFF {
                                (usage >> 16, usage & 0xFFFF)
                            } else {
                                (g.usage_page, usage)
                            };
                            out.push(Collection { usage_page: page, usage: u, reports: BTreeMap::new() });
                        }
                        depth += 1;
                    }
                    0xC => depth = depth.saturating_sub(1),
                    _ => {}
                }
                usages.clear(); // locals reset after every main item
            }
            // Global
            1 => match tag {
                0x0 => g.usage_page = val,
                0x7 => g.report_size = val,
                0x8 => g.report_id = val as u8,
                0x9 => g.report_count = val,
                0xA => stack.push(g),
                0xB => {
                    if let Some(p) = stack.pop() {
                        g = p;
                    }
                }
                _ => {}
            },
            // Local
            2 if tag == 0x0 => {
                usages.push(if size == 4 { val } else { val & 0xFFFF });
            }
            _ => {}
        }
    }
    out
}

pub fn bytes(bits: u32) -> u32 {
    bits.div_ceil(8)
}
