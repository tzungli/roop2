// roo-output
pub mod asio;
mod drift;
pub use drift::publish_player_buffered_ms;
pub mod mmcss;
pub mod wasapi_exclusive;
pub mod wasapi_shared;
pub mod wasapi_capture;
pub mod mic_recorder;
pub mod session_volume;
pub mod system_mute;
pub mod probe;
pub mod win_device_format;

pub use asio::*;
pub use mmcss::*;
pub use wasapi_exclusive::*;
pub use wasapi_shared::*;
pub use wasapi_capture::*;
pub use mic_recorder::*;
pub use session_volume::*;
pub use system_mute::*;
pub use probe::*;
pub use win_device_format::*;

pub(crate) fn is_live_input_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("airplay-rx")
        || lower.contains("capture-rx")
        || lower.contains("dlna-rx")
        || lower.contains("radio-rx")
        || lower.contains("live-rx")
}

/// Computes DAC hardware PLL / relay clock-lock silence pre-roll duration in milliseconds.
/// Ensures clock-switching hardware relays and PLLs lock cleanly before consuming frame 0
/// so the first second is never truncated or compressed.
pub(crate) fn compute_dac_preroll_ms(
    rate_or_mode_changed: bool,
    is_dsd: bool,
    is_live: bool,
    is_seek: bool,
) -> u64 {
    if is_seek {
        0
    } else if is_live {
        120
    } else if rate_or_mode_changed {
        if is_dsd {
            650
        } else {
            500
        }
    } else if is_dsd {
        250
    } else {
        200
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_dac_preroll_ms_branches() {
        assert_eq!(compute_dac_preroll_ms(true, true, false, true), 0);
        assert_eq!(compute_dac_preroll_ms(true, false, true, false), 120);
        assert_eq!(compute_dac_preroll_ms(true, true, false, false), 650);
        assert_eq!(compute_dac_preroll_ms(true, false, false, false), 500);
        assert_eq!(compute_dac_preroll_ms(false, true, false, false), 250);
        assert_eq!(compute_dac_preroll_ms(false, false, false, false), 200);
    }

    #[test]
    fn test_is_live_input_url() {
        assert!(is_live_input_url("http://127.0.0.1:39840/airplay-rx/live"));
        assert!(is_live_input_url("http://127.0.0.1:39840/CAPTURE-RX/1"));
        assert!(is_live_input_url("http://127.0.0.1:39840/dlna-rx/1"));
        assert!(is_live_input_url("http://127.0.0.1:39840/live-rx/1"));
        assert!(!is_live_input_url("http://127.0.0.1:39840/stream?id=123"));
    }
}
