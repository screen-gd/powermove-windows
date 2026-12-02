//! The machine's facts for the super properties and the performance
//! summary, read on the telemetry thread.

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "macos")]
pub use darwin::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(test)]
mod tests {
    #[test]
    fn the_machine_answers() {
        assert!(super::ram_bytes() > 1 << 30);
        assert_ne!(super::chip(), "unknown");
        assert!(super::macos_version().contains('.'));
        assert!(super::footprint() > 0);
        let start = super::process_start().unwrap();
        assert!(start > super::boot_time().unwrap());
        let _ = (super::on_battery(), super::thermal_state(), super::locale());
    }
}
