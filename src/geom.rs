//! The point type shared code uses. On macOS it is Core Graphics' own, so it
//! goes to the system as it is; elsewhere it has the same shape. Coordinates
//! are global: points on macOS, physical pixels of the virtual screen on Windows.

#[cfg(target_os = "macos")]
pub use core_graphics::geometry::CGPoint as Point;

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[cfg(not(target_os = "macos"))]
impl Point {
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}
