#[cfg(not(target_arch = "wasm32"))]
pub use std::time::Instant;

#[cfg(target_arch = "wasm32")]
pub use wasm::Instant;

#[cfg(target_arch = "wasm32")]
mod wasm {
    #[derive(Debug, Clone, Copy)]
    pub struct Instant {
        // Milliseconds since the Unix epoch, from the JavaScript clock.
        millis: f64,
    }

    impl Instant {
        pub fn now() -> Self {
            Instant {
                millis: js_sys::Date::now(),
            }
        }

        pub fn duration_since(&self, earlier: Instant) -> std::time::Duration {
            let millis = self.millis - earlier.millis;
            assert!(millis >= 0.0, "Duration is negative");
            std::time::Duration::from_secs_f64(millis / 1000.0)
        }
    }
}
