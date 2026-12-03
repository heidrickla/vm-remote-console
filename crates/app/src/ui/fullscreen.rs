use eframe::egui;

#[derive(Default)]
pub struct ExitControl {
    visible_until: f64,
    pointer_owned: bool,
}

pub struct ExitResponse {
    pub clicked: bool,
    pub blocks_input: bool,
}
impl ExitControl {
    pub fn show(&mut self, ctx: &egui::Context) -> ExitResponse {
        let (now, pointer, screen) =
            ctx.input(|i| (i.time, i.pointer.hover_pos(), i.viewport_rect()));
        if let Some(pos) = pointer {
            let top = pos.y - screen.top();
            let centered = (pos.x - screen.center().x).abs() <= 80.0;
            if centered && (top <= 12.0 || (self.visible_until > now && top <= 110.0)) {
                self.visible_until = now + 1.0;
            }
        }
        if self.visible_until <= now && !self.pointer_owned {
            return ExitResponse {
                clicked: false,
                blocks_input: false,
            };
        }
        let response = egui::Area::new(egui::Id::unique("fullscreen_exit"))
            .order(egui::Order::Foreground)
            .default_size(egui::vec2(44.0, 44.0))
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 32.0))
            .show(ctx, |ui| {
                let (rect, response) =
                    ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::click());
                ui.painter().circle_filled(
                    rect.center(),
                    22.0,
                    if response.hovered() {
                        egui::Color32::from_gray(65)
                    } else {
                        egui::Color32::from_gray(36)
                    },
                );
                let c = rect.center();
                let stroke = egui::Stroke::new(1.5, egui::Color32::WHITE);
                ui.painter().line_segment(
                    [c + egui::vec2(-5.0, -5.0), c + egui::vec2(5.0, 5.0)],
                    stroke,
                );
                ui.painter().line_segment(
                    [c + egui::vec2(-5.0, 5.0), c + egui::vec2(5.0, -5.0)],
                    stroke,
                );
                response.on_hover_text("Leave fullscreen (F11)")
            })
            .inner;
        let over_control = pointer.is_some_and(|pos| response.rect.contains(pos));
        let was_owned = self.pointer_owned;
        if over_control && ctx.input(|i| i.pointer.any_pressed()) {
            self.pointer_owned = true;
        }
        let blocks_input = over_control || was_owned || self.pointer_owned;
        if !ctx.input(|i| i.pointer.any_down()) {
            self.pointer_owned = false;
        }
        ExitResponse {
            clicked: response.clicked(),
            blocks_input,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(
        ctx: &egui::Context,
        control: &mut ExitControl,
        time: f64,
        events: Vec<egui::Event>,
    ) -> ExitResponse {
        let mut result = None;
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ui| {
                result = Some(control.show(ui.ctx()));
            },
        )
        .drop_without_applying_deltas();
        result.unwrap()
    }
    #[test]
    fn hover_exit_is_hidden_until_top_center_and_owns_press_through_release() {
        let ctx = egui::Context::default();
        let mut control = ExitControl::default();
        assert!(
            !frame(
                &ctx,
                &mut control,
                1.0,
                vec![egui::Event::PointerMoved(egui::pos2(10.0, 1.0))]
            )
            .blocks_input
        );
        frame(
            &ctx,
            &mut control,
            2.0,
            vec![egui::Event::PointerMoved(egui::pos2(500.0, 1.0))],
        );
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let pos = egui::pos2(500.0, 54.0);
        frame(
            &ctx,
            &mut control,
            2.05,
            vec![egui::Event::PointerMoved(pos)],
        );
        let down = frame(
            &ctx,
            &mut control,
            2.1,
            vec![egui::Event::PointerMoved(pos), button(pos, true)],
        );
        assert!(down.blocks_input);
        assert!(!down.clicked);
        let up = frame(&ctx, &mut control, 2.2, vec![button(pos, false)]);
        assert!(up.blocks_input);
        assert!(up.clicked);
        assert!(
            !frame(
                &ctx,
                &mut control,
                4.0,
                vec![egui::Event::PointerMoved(egui::pos2(20.0, 300.0))]
            )
            .blocks_input
        );
    }
}
