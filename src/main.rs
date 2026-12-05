#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod desktop;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([820.0, 750.0])
            .with_min_inner_size([570.0, 550.0])
            .with_drag_and_drop(true),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "Parity · File integrity",
        options,
        Box::new(|context| Ok(Box::new(desktop::Desktop::new(&context.egui_ctx)))),
    )
}
