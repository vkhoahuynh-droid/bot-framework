//! Game-agnostic Android driver starter: the bot run protocol (CLI, JSON-line events,
//! exit codes, `report.json`), a device transport trait with adb-from-PC and on-device
//! shell (sh / su / Shizuku) implementations, input drivers (persistent injector, root
//! evdev, shell input), focus classification and ad handling, ad-control detectors,
//! self-recording, a root heap-scan data oracle, and a deterministic humanizer.

pub mod ad;
pub mod adb;
pub mod contract;
pub mod humanizer;
pub mod inject;
pub mod oracle;
pub mod transport;
pub mod vision;
pub mod watch;

pub use adb::{AdbClient, AdbTransport, Device, DynDevice, LocalDevice};
pub use transport::{DeviceTransport, LocalShell, LocalShellTransport, TransportError};
