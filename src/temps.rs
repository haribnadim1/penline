//! Temperatures of the chip and the battery, from the sensors macOS itself reads. Nothing is installed and no password is needed.
use objc2::{msg_send, rc::Retained, runtime::AnyObject};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, ns_string};
use std::ffi::{CStr, c_void};

type Create = unsafe extern "C" fn(*const c_void) -> *mut AnyObject;
type SetMatching = unsafe extern "C" fn(*const AnyObject, *const c_void) -> i32;
type CopyServices = unsafe extern "C" fn(*const AnyObject) -> *mut NSArray<AnyObject>;
type CopyProperty = unsafe extern "C" fn(*const AnyObject, *const c_void) -> *mut AnyObject;
type CopyEvent = unsafe extern "C" fn(*const AnyObject, i64, i32, i64) -> *mut AnyObject;
type FloatValue = unsafe extern "C" fn(*const AnyObject, i32) -> f64;

const TEMPERATURE: i64 = 15;

pub struct Thermometer {
    chip: Vec<Retained<AnyObject>>,
    battery: Vec<Retained<AnyObject>>,
    copy_event: CopyEvent,
    value: FloatValue,
    /// The sensors belong to it.
    _client: Retained<AnyObject>,
}

/// Apple does not document these functions, so any of them may be missing one day. Then there is no number.
fn symbol(name: &CStr) -> Option<*mut c_void> {
    // SAFETY: plain lookup by name.
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!p.is_null()).then_some(p)
}

impl Thermometer {
    pub fn new() -> Option<Self> {
        // SAFETY: the signatures are those used by IOKit's own event system. "Create" and "Copy" hand over
        // one reference, which Retained releases. Foundation and Core Foundation objects are interchangeable.
        unsafe {
            let create: Create = std::mem::transmute(symbol(c"IOHIDEventSystemClientCreate")?);
            let set_matching: SetMatching = std::mem::transmute(symbol(c"IOHIDEventSystemClientSetMatching")?);
            let copy_services: CopyServices = std::mem::transmute(symbol(c"IOHIDEventSystemClientCopyServices")?);
            let copy_property: CopyProperty = std::mem::transmute(symbol(c"IOHIDServiceClientCopyProperty")?);
            let copy_event: CopyEvent = std::mem::transmute(symbol(c"IOHIDServiceClientCopyEvent")?);
            let value: FloatValue = std::mem::transmute(symbol(c"IOHIDEventGetFloatValue")?);

            let client = Retained::from_raw(create(std::ptr::null()))?;
            // Apple's own page for sensors, and temperature on it.
            let wanted = NSDictionary::from_slices(
                &[ns_string!("PrimaryUsagePage"), ns_string!("PrimaryUsage")],
                &[&*NSNumber::new_i32(0xff00), &*NSNumber::new_i32(5)]);
            set_matching(&*client, Retained::as_ptr(&wanted).cast());
            let services = Retained::from_raw(copy_services(&*client))?;
            let key: *const NSString = ns_string!("Product");
            let (mut chip, mut battery) = (Vec::new(), Vec::new());
            for s in services.iter() {
                let Some(name) = Retained::from_raw(copy_property(&*s, key.cast())) else { continue };
                let is_text: bool = msg_send![&*name, isKindOfClass: objc2::class!(NSString)];
                if !is_text { continue; }
                let name = Retained::cast_unchecked::<NSString>(name).to_string();
                // "PMU tdie3" is on the chip itself. The rest sit on the board and the storage.
                if name.contains("tdie") { chip.push(s); } else if name == "gas gauge battery" { battery.push(s); }
            }
            (!chip.is_empty() || !battery.is_empty()).then_some(Self { chip, battery, copy_event, value, _client: client })
        }
    }

    /// The hottest spot on the chip, in degrees Celsius.
    pub fn chip(&self) -> Option<f64> { self.hottest(&self.chip) }

    /// The warmest of the battery's own sensors, in degrees Celsius.
    pub fn battery(&self) -> Option<f64> { self.hottest(&self.battery) }

    fn hottest(&self, sensors: &[Retained<AnyObject>]) -> Option<f64> {
        sensors.iter().filter_map(|s| {
            // SAFETY: as in `new`. The value is asked for in the same type as the event.
            let t = unsafe {
                let event = Retained::from_raw((self.copy_event)(&**s, TEMPERATURE, 0, 0))?;
                (self.value)(&*event, (TEMPERATURE as i32) << 16)
            };
            // An unused sensor reports zero or less.
            (t > 0.0 && t < 130.0).then_some(t)
        }).max_by(f64::total_cmp)
    }
}

/// 0 is cool and green, 4 is hot and red.
pub fn chip_level(celsius: f64) -> usize { level(celsius, [60.0, 75.0, 85.0, 95.0]) }

/// Batteries mind heat much earlier than chips.
pub fn battery_level(celsius: f64) -> usize { level(celsius, [35.0, 38.0, 41.0, 45.0]) }

fn level(celsius: f64, steps: [f64; 4]) -> usize { steps.iter().filter(|s| celsius >= **s).count() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn green_to_red() {
        assert_eq!([44.0, 60.0, 80.0, 90.0, 101.0].map(chip_level), [0, 1, 2, 3, 4]);
        assert_eq!([30.0, 35.0, 40.0, 42.0, 45.0].map(battery_level), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn a_reading_is_believable() {
        // Not every Mac has these sensors, a virtual one for example.
        let Some(now) = Thermometer::new() else { return };
        for t in [now.chip(), now.battery()].into_iter().flatten() { assert!((5.0..125.0).contains(&t), "{t}"); }
    }
}
