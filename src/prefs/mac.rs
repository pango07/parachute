//! Preferences kept in the app's user defaults.

use objc2_foundation::{NSString, NSUserDefaults};

fn defaults() -> objc2::rc::Retained<NSUserDefaults> {
    NSUserDefaults::standardUserDefaults()
}

pub fn flag(key: &str) -> Option<bool> {
    let key = NSString::from_str(key);
    if defaults().objectForKey(&key).is_none() { None } else { Some(defaults().boolForKey(&key)) }
}

pub fn set_flag(key: &str, on: bool) {
    defaults().setBool_forKey(on, &NSString::from_str(key));
}

pub fn string(key: &str) -> Option<String> {
    defaults().stringForKey(&NSString::from_str(key)).map(|v| v.to_string())
}

pub fn set_string(key: &str, value: &str) {
    unsafe { defaults().setObject_forKey(Some(&NSString::from_str(value)), &NSString::from_str(key)) };
}

pub fn remove(key: &str) {
    defaults().removeObjectForKey(&NSString::from_str(key));
}
