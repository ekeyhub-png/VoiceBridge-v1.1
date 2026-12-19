use crate::state::StageStatus;
use crate::ui::VoiceBridgeApp;
use eframe::egui;
use std::sync::atomic::Ordering;

#[cfg(target_os = "windows")]
fn apply_win32_colorkey(title: &str, key_rgb: [u8; 3]) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_LAYERED: i32 = 0x0008_0000;
    const LWA_COLORKEY: u32 = 0x0000_0001;

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> isize;
        fn GetWindowLongW(h_wnd: isize, n_index: i32) -> i32;
        fn SetWindowLongW(h_wnd: isize, n_index: i32, dw_new_long: i32) -> i32;
        fn SetLayeredWindowAttributes(h_wnd: isize, cr_key: u32, b_alpha: u8, dw_flags: u32) -> i32;
    }

    let wide: Vec<u16> = OsStr::new(title)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), wide.as_ptr());
        if hwnd != 0 {
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
            if (ex & WS_EX_LAYERED) == 0 {
                SetWindowLongW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED);
            }
            // COLORREF в Windows имеет формат 0x00BBGGRR
            let colorkey: u32 = ((key_rgb[2] as u32) << 16)
                | ((key_rgb[1] as u32) << 8)
                | (key_rgb[0] as u32);
            SetLayeredWindowAttributes(hwnd, colorkey, 255, LWA_COLORKEY);
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn apply_win32_colorkey(_title: &str, _key_rgb: [u8; 3]) {}

fn status_color(s: StageStatus) -> egui::Color32 {
    match s {
        StageStatus::Idle => egui::Color32::from_rgb(234, 179, 8),   // Жёлтый
        StageStatus::Active => egui::Color32::from_rgb(239, 68, 68), // Красный
        StageStatus::Done => egui::Color32::from_rgb(34, 197, 94),   // Зелёный
    }
}

pub fn render_subtitles_viewport(app: &mut VoiceBridgeApp, ctx: &egui::Context) {
    let (pos, size, locked, _opacity, font_size) = app
        .state
        .config
        .read()
        .map(|c| {
            (
                c.subtitles.pos,
                c.subtitles.size,
                c.subtitles.locked,
                c.subtitles.bg_opacity,
                c.subtitles.font_size,
            )
        })
        .unwrap_or(([420.0, 780.0], [680.0, 140.0], false, 0.45, 24.0));

    let builder = egui::ViewportBuilder::default()
        .with_title("VoiceBridge Subtitles")
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(!locked)
        .with_mouse_passthrough(locked)
        .with_min_inner_size([360.0, 90.0])
        .with_position(pos)
        .with_inner_size(size);

    let state = app.state.clone();

    ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("voicebridge_subtitles"),
        builder,
        move |ctx, _class| {
            // Динамически применяем блокировку/разблокировку к уже открытому окну
            ctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(locked));
            ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(!locked));

            // Вырезаем цвет-ключ фона через Win32 LWA_COLORKEY: фон прозрачный, элементы чёткие
            let key_rgb: [u8; 3] = [16, 17, 20];
            apply_win32_colorkey("VoiceBridge Subtitles", key_rgb);
            let bg = egui::Color32::from_rgb(key_rgb[0], key_rgb[1], key_rgb[2]);

            let frame = egui::Frame::none()
                .fill(bg)
                .rounding(10.0)
                .inner_margin(10.0)
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    egui::Color32::from_rgb(70, 76, 88),
                ));

            egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
                // --- ВЕРХНЯЯ ПАНЕЛЬ МАРШРУТИЗАЦИИ И КНОПОК ---
                let header_resp = ui.horizontal(|ui| {
                    let routing = state.routing.read().map(|r| r.clone()).unwrap_or_default();
                    let q_count = state.queue_count.load(Ordering::SeqCst);

                    ui.colored_label(status_color(routing.translate), "● Перевод");
                    ui.label("→");
                    ui.colored_label(status_color(routing.tts), "● Озвучка");
                    ui.label("→");
                    ui.colored_label(status_color(routing.send), "● Отправка");

                    if q_count > 0 {
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(
