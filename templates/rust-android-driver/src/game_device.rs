//! [`GameDevice`]: the small, platform-neutral surface a vision bot needs (screenshot,
//! tap, held drag, foreground app, launch, installed version).
//!
//! Android keeps its full shell-based API ([`crate::transport::DeviceTransport`],
//! [`Device`]); iOS has no shell, so it is not forced into that trait. Instead both
//! platforms implement this narrow trait:
//!
//! - [`Device<T>`] (`windows-adb`, `android-local`): delegates to the existing methods.
//! - [`crate::ios::IosWdaDevice`] (`windows-ios`): WebDriverAgent over HTTP.
//!
//! Coordinates are always **screenshot pixels**; each implementation maps them to its
//! own input space (the iOS one divides by the measured pixel-to-point scale).
//!
//! ```no_run
//! use android_driver_starter::{GameDevice, TransportError};
//! fn press_center(dev: &mut dyn GameDevice) -> Result<(), TransportError> {
//!     let png = dev.screenshot_png()?;
//!     let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]) as i32;
//!     let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]) as i32;
//!     dev.tap(w / 2, h / 2)
//! }
//! ```

use crate::adb::{parse_focused_package, Device};
use crate::humanizer::TimedPoint;
use crate::transport::{DeviceTransport, TransportError};

/// Platform-neutral device operations for vision bots. Coordinates are screenshot pixels.
pub trait GameDevice {
    /// PNG bytes of the current screen (signature validated).
    fn screenshot_png(&mut self) -> Result<Vec<u8>, TransportError>;

    /// A single tap at screenshot pixel `(x, y)`.
    fn tap(&mut self, x: i32, y: i32) -> Result<(), TransportError>;

    /// One held drag through `points` (first = down, last = up, `t_ms` = timeline).
    /// An empty slice does nothing.
    fn drag(&mut self, points: &[TimedPoint]) -> Result<(), TransportError>;

    /// Package name (Android) or bundle id (iOS) of the foreground app, if known.
    fn foreground_app(&mut self) -> Result<Option<String>, TransportError>;

    /// Starts the app, or brings it to the front.
    fn launch_app(&mut self, app_id: &str) -> Result<(), TransportError>;

    /// Installed version (`versionCode` on Android, `CFBundleVersion` on iOS); `None` when
    /// the app is missing or the version cannot be read.
    fn installed_version(&mut self, app_id: &str) -> Result<Option<String>, TransportError>;
}

impl<T: DeviceTransport> GameDevice for Device<T> {
    fn screenshot_png(&mut self) -> Result<Vec<u8>, TransportError> {
        self.screencap_png()
    }

    fn tap(&mut self, x: i32, y: i32) -> Result<(), TransportError> {
        // The inherent `Device::tap` (injector / evdev / shell input).
        Device::<T>::tap(self, x, y)
    }

    fn drag(&mut self, points: &[TimedPoint]) -> Result<(), TransportError> {
        if points.is_empty() {
            return Ok(());
        }
        self.swipe_gesture(points).map(|_| ())
    }

    fn foreground_app(&mut self) -> Result<Option<String>, TransportError> {
        let out = self.shell("dumpsys window | grep -E 'mCurrentFocus|mFocusedApp'")?;
        Ok(parse_focused_package(&out))
    }

    fn launch_app(&mut self, app_id: &str) -> Result<(), TransportError> {
        self.launch(app_id)
    }

    fn installed_version(&mut self, app_id: &str) -> Result<Option<String>, TransportError> {
        Ok(self.version_code(app_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::mock::MockTransport;

    #[test]
    fn android_device_delegates_to_existing_methods() {
        const PNG: &[u8] = b"\x89PNG\r\n\x1a\n-fake-";
        let mock = MockTransport::new()
            .on("screencap -p", vec![Ok(PNG.to_vec())])
            .text("input", "")
            .text(
                "resolve-activity",
                "priority=0 preferredOrder=0 match=0x108000\ncom.example.game/.MainActivity",
            )
            .text("am start", "Starting: Intent { cmp=com.example.game/.MainActivity }")
            .text("dumpsys package", "    versionCode=300871 minSdk=23")
            .text(
                "dumpsys window",
                "  mCurrentFocus=Window{1 u0 com.example.game/com.unity3d.player.UnityPlayerActivity}",
            );
        let mut dev = Device::from_transport(mock);
        let game: &mut dyn GameDevice = &mut dev;
        assert_eq!(game.screenshot_png().ok().as_deref(), Some(PNG));
        assert!(game.tap(5, 6).is_ok());
        assert!(game.drag(&[]).is_ok());
        let pts = [
            TimedPoint {
                x: 1,
                y: 2,
                t_ms: 0,
            },
            TimedPoint {
                x: 30,
                y: 40,
                t_ms: 100,
            },
        ];
        assert!(game.drag(&pts).is_ok());
        assert_eq!(
            game.foreground_app().ok().flatten().as_deref(),
            Some("com.example.game")
        );
        assert!(game.launch_app("com.example.game").is_ok());
        assert_eq!(
            game.installed_version("com.example.game")
                .ok()
                .flatten()
                .as_deref(),
            Some("300871")
        );
        let calls = dev.transport.calls();
        assert_eq!(calls[0], "exec_out:screencap -p");
        assert_eq!(calls[1], "shell:input tap 5 6");
        assert!(calls[2].starts_with("shell:input motionevent DOWN 1 2"));
        assert!(calls[3].starts_with("shell:dumpsys window"));
        assert!(calls[4].starts_with("shell:cmd package resolve-activity --brief"));
        assert_eq!(calls[5], "shell:am start -n com.example.game/.MainActivity");
        assert!(calls[6].starts_with("shell:dumpsys package com.example.game"));
        assert_eq!(calls.len(), 7);
        assert!(calls.iter().all(|c| !c.contains("monkey")));
    }
}
