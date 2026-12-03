use crate::config::DisplayMode;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum WindowMode {
    #[default]
    Floating,
    Maximized,
    Fullscreen,
}

#[derive(Default)]
pub struct DisplayState {
    mode: DisplayMode,
    available: Option<[u16; 2]>,
    changed_at: f64,
    requested: Option<[u16; 2]>,
    guest: Option<[u16; 2]>,
    window_mode: WindowMode,
    pending: bool,
}
#[derive(Default, Debug, PartialEq)]
pub struct DisplayActions {
    pub request: Option<[u16; 2]>,
    pub window_guest_size: Option<[u16; 2]>,
}
impl DisplayState {
    pub fn update(
        &mut self,
        now: f64,
        mode: DisplayMode,
        available: [u16; 2],
        guest: [u16; 2],
        can_resize: bool,
        window_mode: WindowMode,
    ) -> DisplayActions {
        let mut actions = DisplayActions::default();
        if mode != self.mode {
            self.mode = mode;
            self.available = None;
            self.requested = None;
            self.guest = None;
            self.pending = false;
        }
        let host_changed = self.available != Some(available) || self.window_mode != window_mode;
        if host_changed {
            self.available = Some(available);
            self.window_mode = window_mode;
            self.changed_at = now;
        }
        let settled = now - self.changed_at >= 0.25;
        if self.requested == Some(guest) {
            self.pending = false;
        }
        // A constrained or delayed reply cannot take ownership of the host window.
        if mode == DisplayMode::ResizeGuest
            && window_mode == WindowMode::Floating
            && !host_changed
            && settled
            && !self.pending
            && self.guest.is_some_and(|old| old != guest)
            && self.requested != Some(guest)
        {
            actions.window_guest_size = Some(guest);
        }
        self.guest = Some(guest);
        if mode == DisplayMode::ResizeGuest
            && can_resize
            && settled
            && self.requested != Some(available)
            && guest != available
        {
            self.requested = Some(available);
            self.pending = true;
            actions.request = Some(available);
        }
        actions
    }
}
pub fn target_size(available: eframe::egui::Vec2, pixels_per_point: f32) -> [u16; 2] {
    [
        (available.x * pixels_per_point)
            .round()
            .clamp(64.0, 16384.0) as u16
            & !1,
        (available.y * pixels_per_point)
            .round()
            .clamp(64.0, 16384.0) as u16
            & !1,
    ]
}
pub fn canvas_size(
    mode: DisplayMode,
    available: eframe::egui::Vec2,
    guest: [usize; 2],
) -> eframe::egui::Vec2 {
    if mode == DisplayMode::Stretch {
        return available;
    }
    let scale = (available.x / guest[0] as f32)
        .min(available.y / guest[1] as f32)
        .max(0.0);
    eframe::egui::vec2(guest[0] as f32 * scale, guest[1] as f32 * scale)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_modes_change_canvas_and_guest_resize_is_debounced_without_feedback() {
        let available = eframe::egui::vec2(1000.0, 600.0);
        assert_eq!(
            canvas_size(DisplayMode::Stretch, available, [800, 600]),
            available
        );
        assert_eq!(
            canvas_size(DisplayMode::Fit, available, [800, 600]),
            eframe::egui::vec2(800.0, 600.0)
        );
        assert_eq!(
            target_size(eframe::egui::vec2(1000.0, 601.0), 1.0),
            [1000, 600]
        );
        let mut state = DisplayState::default();
        let mode = DisplayMode::ResizeGuest;
        assert_eq!(
            state.update(
                0.0,
                mode,
                [1000, 600],
                [800, 600],
                true,
                WindowMode::Floating
            ),
            DisplayActions::default()
        );
        assert_eq!(
            state
                .update(
                    0.1,
                    mode,
                    [1100, 600],
                    [800, 600],
                    true,
                    WindowMode::Floating
                )
                .request,
            None
        );
        assert_eq!(
            state
                .update(
                    0.4,
                    mode,
                    [1100, 600],
                    [800, 600],
                    true,
                    WindowMode::Floating
                )
                .request,
            Some([1100, 600])
        );
        assert_eq!(
            state
                .update(
                    0.5,
                    mode,
                    [1100, 600],
                    [800, 600],
                    true,
                    WindowMode::Floating
                )
                .request,
            None
        );
        assert_eq!(
            state
                .update(
                    0.6,
                    mode,
                    [1100, 600],
                    [1100, 600],
                    true,
                    WindowMode::Floating
                )
                .window_guest_size,
            None
        );
        assert_eq!(
            state
                .update(
                    0.7,
                    mode,
                    [1100, 600],
                    [1280, 720],
                    true,
                    WindowMode::Floating
                )
                .window_guest_size,
            Some([1280, 720])
        );
        assert_eq!(
            state
                .update(
                    0.8,
                    mode,
                    [1280, 720],
                    [1280, 720],
                    true,
                    WindowMode::Floating
                )
                .request,
            None
        );
        let mut unsupported = DisplayState::default();
        unsupported.update(
            0.0,
            mode,
            [1000, 600],
            [800, 600],
            false,
            WindowMode::Floating,
        );
        assert_eq!(
            unsupported
                .update(
                    1.0,
                    mode,
                    [1000, 600],
                    [800, 600],
                    false,
                    WindowMode::Floating
                )
                .request,
            None
        );
    }

    #[test]
    fn native_window_modes_retain_geometry_through_guest_changes() {
        for window in [WindowMode::Maximized, WindowMode::Fullscreen] {
            let mut state = DisplayState::default();
            let mode = DisplayMode::ResizeGuest;
            state.update(
                0.0,
                mode,
                [1200, 800],
                [1200, 800],
                true,
                WindowMode::Floating,
            );
            // The native maximize or fullscreen transition and an unrelated guest update.
            assert_eq!(
                state.update(1.0, mode, [1900, 1000], [1280, 720], true, window),
                DisplayActions::default()
            );
            // No pending request yet, but the guest cannot restore a managed window.
            let actions = state.update(1.3, mode, [1900, 1000], [1366, 768], true, window);
            assert_eq!(actions.window_guest_size, None);
            assert_eq!(actions.request, Some([1900, 1000]));
            assert_eq!(
                state.update(1.4, mode, [1900, 1000], [1900, 1000], true, window),
                DisplayActions::default()
            );
            assert_eq!(
                state.update(2.0, mode, [1900, 1000], [1024, 768], true, window),
                DisplayActions::default()
            );
            // Restore also establishes host ownership until the new target is acknowledged.
            assert_eq!(
                state.update(
                    3.0,
                    mode,
                    [1200, 800],
                    [1900, 1000],
                    true,
                    WindowMode::Floating
                ),
                DisplayActions::default()
            );
            assert_eq!(
                state
                    .update(
                        3.3,
                        mode,
                        [1200, 800],
                        [1900, 1000],
                        true,
                        WindowMode::Floating
                    )
                    .request,
                Some([1200, 800])
            );
            assert_eq!(
                state.update(
                    3.4,
                    mode,
                    [1200, 800],
                    [1200, 800],
                    true,
                    WindowMode::Floating
                ),
                DisplayActions::default()
            );
            assert_eq!(
                state
                    .update(
                        4.0,
                        mode,
                        [1200, 800],
                        [1024, 768],
                        true,
                        WindowMode::Floating
                    )
                    .window_guest_size,
                Some([1024, 768])
            );
        }
    }

    #[test]
    fn delayed_and_constrained_replies_do_not_resize_the_host() {
        let mut state = DisplayState::default();
        let mode = DisplayMode::ResizeGuest;
        let window = WindowMode::Floating;
        state.update(0.0, mode, [1000, 600], [800, 600], true, window);
        assert_eq!(
            state
                .update(0.3, mode, [1000, 600], [800, 600], true, window)
                .request,
            Some([1000, 600])
        );
        // Another host resize supersedes the unanswered request.
        assert_eq!(
            state.update(0.4, mode, [1400, 900], [900, 600], true, window),
            DisplayActions::default()
        );
        assert_eq!(
            state
                .update(0.7, mode, [1400, 900], [900, 600], true, window)
                .request,
            Some([1400, 900])
        );
        for (time, guest) in [(0.8, [1000, 600]), (1.0, [1280, 720]), (10.0, [1024, 768])] {
            assert_eq!(
                state.update(time, mode, [1400, 900], guest, true, window),
                DisplayActions::default()
            );
        }
        assert_eq!(
            state.update(11.0, mode, [1400, 900], [1400, 900], true, window),
            DisplayActions::default()
        );
        assert_eq!(
            state
                .update(12.0, mode, [1400, 900], [1280, 720], true, window)
                .window_guest_size,
            Some([1280, 720])
        );
        // Changing display preference releases the old pending request.
        state.update(
            13.0,
            DisplayMode::Fit,
            [1400, 900],
            [1280, 720],
            true,
            window,
        );
        state.update(14.0, mode, [1400, 900], [1280, 720], false, window);
        assert_eq!(
            state
                .update(15.0, mode, [1400, 900], [1024, 768], false, window)
                .window_guest_size,
            Some([1024, 768])
        );
    }

    #[test]
    fn resolution_targets_are_even_in_physical_pixels() {
        for (logical, scale, expected) in [
            ([1001.0, 601.0], 1.0, [1000, 600]),
            ([801.0, 601.0], 1.25, [1000, 750]),
            ([1.0, 1.0], 1.0, [64, 64]),
            ([20000.0, 20000.0], 2.0, [16384, 16384]),
        ] {
            assert_eq!(
                target_size(eframe::egui::vec2(logical[0], logical[1]), scale),
                expected
            );
        }
    }
}
