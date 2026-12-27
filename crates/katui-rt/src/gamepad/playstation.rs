//! `PlayStation` pads over Bluetooth on macOS. The system switches them to
//! their extended reports, which carry no standard HID buttons or axes, so
//! gilrs sees the pad and never a press, and we decode the reports here.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::sync::{Arc, Mutex};

use hidapi::{HidApi, HidDevice};

use super::{Reading, SONY};

const DUALSHOCK_4: [u16; 2] = [0x05c4, 0x09cc];
const DUALSENSE: [u16; 2] = [0x0ce6, 0x0df2];

/// How long a reading thread waits for a report before it checks whether
/// anyone still listens.
const WAIT_MS: i32 = 200;

/// The extended Bluetooth report one `PlayStation` pad sent, decoded into
/// the standard layout; `None` for any other report.
pub(super) fn decode(product: u16, report: &[u8]) -> Option<Reading> {
    match report.first()? {
        0x31 if DUALSENSE.contains(&product) => dualsense(report.get(2..)?),
        0x11 if DUALSHOCK_4.contains(&product) => dualshock_4(report.get(3..)?),
        _ => None,
    }
}

fn dualsense(controls: &[u8]) -> Option<Reading> {
    let &[lx, ly, rx, ry, l2, r2, _, face, shoulders, middle, ..] = controls else {
        return None;
    };
    Some(reading([lx, ly, rx, ry], [l2, r2], face, shoulders, middle))
}

fn dualshock_4(controls: &[u8]) -> Option<Reading> {
    let &[lx, ly, rx, ry, face, shoulders, middle, l2, r2, ..] = controls else {
        return None;
    };
    Some(reading([lx, ly, rx, ry], [l2, r2], face, shoulders, middle))
}

/// Both models share these bytes: the face buttons over the D-pad's hat,
/// then the shoulders and sticks, then the logo and the touchpad.
fn reading(sticks: [u8; 4], triggers: [u8; 2], face: u8, shoulders: u8, middle: u8) -> Reading {
    let bit = |byte: u8, place: u8| f32::from((byte >> place) & 1);
    let hat = face & 0x0f;
    let toward = |directions: [u8; 3]| f32::from(u8::from(directions.contains(&hat)));
    let [left_trigger, right_trigger] = triggers.map(|travel| f32::from(travel) / 255.0);
    Reading {
        buttons: [
            bit(face, 5),
            bit(face, 6),
            bit(face, 4),
            bit(face, 7),
            bit(shoulders, 0),
            bit(shoulders, 1),
            left_trigger,
            right_trigger,
            bit(shoulders, 4),
            bit(shoulders, 5),
            bit(shoulders, 6),
            bit(shoulders, 7),
            toward([7, 0, 1]),
            toward([3, 4, 5]),
            toward([5, 6, 7]),
            toward([1, 2, 3]),
            bit(middle, 0),
            bit(middle, 1),
        ],
        axes: sticks.map(|stick| ((f32::from(stick) - 128.0) / 127.0).clamp(-1.0, 1.0)),
    }
}

/// What one pad's reading thread shares with the watcher.
struct Slot {
    product: u16,
    latest: Option<Reading>,
    gone: bool,
}

/// The `PlayStation` pads we read raw, each on a thread of its own.
pub(super) struct Raw {
    api: Option<HidApi>,
    slots: BTreeMap<CString, Arc<Mutex<Slot>>>,
}

impl Raw {
    pub(super) fn new() -> Self {
        let mut raw = Self {
            api: HidApi::new().ok(),
            slots: BTreeMap::new(),
        };
        raw.refresh();
        raw
    }

    /// Drop the pads that went away and start reading the ones that came.
    pub(super) fn refresh(&mut self) {
        self.slots
            .retain(|_, slot| slot.lock().is_ok_and(|slot| !slot.gone));
        let Some(api) = self.api.as_mut() else {
            return;
        };
        if api.refresh_devices().is_err() {
            return;
        }
        for info in api.device_list() {
            let product = info.product_id();
            let wanted = info.vendor_id() == SONY
                && (DUALSENSE.contains(&product) || DUALSHOCK_4.contains(&product));
            if !wanted || self.slots.contains_key(info.path()) {
                continue;
            }
            let Ok(device) = info.open_device(api) else {
                continue;
            };
            let slot = Arc::new(Mutex::new(Slot {
                product,
                latest: None,
                gone: false,
            }));
            self.slots.insert(info.path().to_owned(), Arc::clone(&slot));
            std::thread::spawn(move || listen(&device, product, &slot));
        }
    }

    pub(super) fn is_reading(&self) -> bool {
        !self.slots.is_empty()
    }

    /// The latest reading of the `nth` pad of `product`. Two pads of one
    /// model pair with gilrs's in the order the system lists them.
    pub(super) fn reading(&self, product: u16, nth: usize) -> Option<Reading> {
        self.slots
            .values()
            .filter_map(|slot| slot.lock().ok())
            .filter(|slot| slot.product == product)
            .nth(nth)?
            .latest
    }
}

fn listen(device: &HidDevice, product: u16, slot: &Arc<Mutex<Slot>>) {
    let mut report = [0; 128];
    // the watcher holds the other reference, so we stop once it lets go
    while Arc::strong_count(slot) > 1 {
        let Ok(length) = device.read_timeout(&mut report, WAIT_MS) else {
            break;
        };
        let decoded = report
            .get(..length)
            .and_then(|report| decode(product, report));
        if let (Some(reading), Ok(mut slot)) = (decoded, slot.lock()) {
            slot.latest = Some(reading);
        }
    }
    if let Ok(mut slot) = slot.lock() {
        slot.gone = true;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{PadAxis, PadButton};
    use super::decode;

    const DUALSENSE: u16 = 0x0ce6;

    /// A `DualSense` Bluetooth report with the given controls after the
    /// report id and its sequence byte.
    fn dualsense(controls: [u8; 10]) -> Vec<u8> {
        let mut report = vec![0x31, 0];
        report.extend(controls);
        report.resize(78, 0);
        report
    }

    #[test]
    fn a_dualsense_report_reads_as_the_standard_layout() {
        // left stick hard left, cross and the D-pad's up-right, L2 half way,
        // options and the touchpad
        let report = dualsense([0, 128, 128, 255, 128, 0, 0, 0x21, 0x20, 0x02]);
        let reading = decode(DUALSENSE, &report).expect("a report it knows");
        let button = |button: PadButton| reading.buttons[button as usize];
        assert_eq!(button(PadButton::South), 1.0);
        assert_eq!(button(PadButton::East), 0.0);
        assert_eq!(button(PadButton::Up), 1.0);
        assert_eq!(button(PadButton::Right), 1.0);
        assert_eq!(button(PadButton::Down), 0.0);
        assert_eq!(button(PadButton::Start), 1.0);
        assert_eq!(button(PadButton::Touchpad), 1.0);
        assert!((button(PadButton::LeftTrigger) - 0.5).abs() < 0.01);
        assert_eq!(reading.axes[PadAxis::LeftX as usize], -1.0);
        assert_eq!(reading.axes[PadAxis::LeftY as usize], 0.0);
        assert_eq!(reading.axes[PadAxis::RightY as usize], 1.0);
    }

    #[test]
    fn the_hat_at_rest_holds_no_direction_and_other_reports_pass() {
        let report = dualsense([128, 128, 128, 128, 0, 0, 0, 0x08, 0, 0]);
        let reading = decode(DUALSENSE, &report).expect("a report it knows");
        assert!(reading.buttons.iter().all(|&value| value == 0.0));
        assert_eq!(
            decode(DUALSENSE, &[0x01, 128, 128]),
            None,
            "the simple report"
        );
        assert_eq!(decode(0x05c4, &report), None, "a DualShock 4 sends 0x11");
        assert_eq!(decode(DUALSENSE, &report[..8]), None, "a cut report");
    }
}
