//! Game-agnostic Android driver starter: input transports (persistent injector, root
//! evdev, shell input), focus classification and ad handling, ad-control detectors,
//! self-recording, a root heap-scan data oracle, and a deterministic humanizer.

pub mod ad;
pub mod adb;
pub mod humanizer;
pub mod inject;
pub mod oracle;
pub mod vision;
pub mod watch;
