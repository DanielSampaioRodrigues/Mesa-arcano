use std::cmp::min;
use std::io::Cursor;
use std::iter::Iterator;
use std::net::IpAddr;
use std::sync::atomic::AtomicBool;

use fltk::app;
use fltk::enums::{Align, Color, FrameType, LabelType};
use fltk::image::PngImage;
use fltk::menu::Choice;
use std::sync::{mpsc, Arc, Mutex};
use tracing::{error, warn};

use fltk::{
    app::App,
    button::{Button, CheckButton},
    frame::Frame,
    input::Input,
    output::Output,
    prelude::*,
    text::{TextBuffer, TextDisplay},
    window::Window,
};


use crate::config::{write_config, Config};
use crate::protocol::{CustomInputAreas, Rect};
use crate::web::Web2UiMessage::UInputInaccessible;

const PETROLEO: Color = Color::from_hex(0x0f3d45);
const CREME: Color = Color::from_hex(0xf4ead6);
const VERMELHO: Color = Color::from_hex(0xc9362b);

/// Endereço deste PC na rede local. Nenhum dado é enviado: o "connect" de um socket UDP só
/// faz o sistema escolher a placa de rede de saída.
fn ip_local() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

fn nome_do_pc() -> Option<String> {
    let n = std::env::var("COMPUTERNAME").ok()?.to_lowercase();
    let ok = !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    ok.then(|| format!("{n}.local"))
}

fn qr_png(texto: &str, lado: u32) -> Option<PngImage> {
    use image::Luma;
    let img = qrcode::QrCode::new(texto).ok()?.render::<Luma<u8>>().build();
    let img = image::DynamicImage::ImageLuma8(img).resize_exact(
        lado,
        lado,
        image::imageops::FilterType::Nearest,
    );
    let mut buf = vec![];
    img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
        .ok()?;
    PngImage::from_data(&buf).ok()
}

pub fn run(config: &Config, log_receiver: mpsc::Receiver<String>) {
    let app = App::default().with_scheme(fltk::app::AppScheme::Gtk);
    app::background(0xf4, 0xea, 0xd6);
    app::foreground(0x0f, 0x3d, 0x45);
    app::set_font_size(15);

    let mut config = config.clone();
    // Sem código, qualquer aparelho da rede poderia mexer no PC. Cria um na primeira vez.
    if config.access_code.as_deref().unwrap_or("").is_empty() {
        config.access_code = Some(format!("{:06}", rand::random::<u32>() % 1_000_000));
    }

    let mut wind = Window::default()
        .with_size(640, 560)
        .center_screen()
        .with_label("Mesa Arcano");
    wind.set_xclass("mesa-arcano");
    wind.set_color(CREME);
    if let Ok(icone) = PngImage::from_data(crate::web::ICONE_PNG) {
        wind.set_icon(Some(icone));
    }
    wind.set_callback(move |_win| app.quit());

    let mut topo = Frame::new(0, 0, 640, 84, "");
    topo.set_frame(FrameType::FlatBox);
    topo.set_color(PETROLEO);
    let mut titulo = Frame::new(24, 12, 400, 34, "Mesa Arcano");
    titulo.set_label_color(CREME);
    titulo.set_label_size(24);
    titulo.set_align(Align::Left | Align::Inside);
    let mut estado = Frame::new(24, 46, 420, 24, "Desligada");
    estado.set_label_color(CREME);
    estado.set_align(Align::Left | Align::Inside);

    let mut but_toggle = Button::new(470, 22, 146, 42, "Ligar");
    but_toggle.set_color(VERMELHO);
    but_toggle.set_label_color(CREME);
    but_toggle.set_frame(FrameType::FlatBox);
    but_toggle.clear_visible_focus();

    let mut qr_frame = Frame::new(24, 104, 240, 240, "");
    qr_frame.set_frame(FrameType::FlatBox);
    qr_frame.set_color(Color::White);

    let mut passos = Frame::new(288, 104, 328, 92, "");
    passos.set_align(Align::Left | Align::Top | Align::Inside | Align::Wrap);
    passos.set_label(
        "Na primeira vez, aponte a câmera do iPad para o código. Depois, adicione a página à \
         Tela de Início e use o ícone.",
    );
    let mut saida = Output::new(288, 226, 328, 32, "Endereço");
    saida.set_align(Align::TopLeft);
    let mut but_troca = Button::new(288, 266, 328, 34, "Não abriu? Usar o número do PC");
    but_troca.set_color(CREME);
    but_troca.clear_visible_focus();
    let mut input_codigo = Input::new(408, 312, 208, 32, "Código");
    input_codigo.set_value(config.access_code.as_deref().unwrap_or(""));
    input_codigo.set_tooltip("Só quem tem o código consegue abrir a Mesa.");

    let mut check_auto = CheckButton::new(24, 362, 280, 28, "Ligar ao abrir o programa");
    check_auto.set_checked(config.auto_start);
    let mut check_nvenc = CheckButton::new(312, 362, 304, 28, "Usar a placa de vídeo (NVENC)");
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    check_nvenc.set_checked(config.try_nvenc);
    check_nvenc.set_tooltip("Teste se a imagem estiver atrasada ou o PC pesado. Vale ao religar.");
    for c in [&mut check_auto, &mut check_nvenc] {
        c.clear_visible_focus();
    }

    let mut output = TextDisplay::new(24, 424, 592, 112, "Avisos");
    output.set_align(Align::TopLeft);
    output.set_text_size(12);
    output.set_buffer(TextBuffer::default());
    let output_buf = Arc::new(Mutex::new(output.buffer().unwrap()));

    wind.end();
    wind.show();

    std::thread::spawn(move || {
        while let Ok(log_message) = log_receiver.recv() {
            output_buf.lock().unwrap().append(&log_message);
            app::awake();
        }
    });

    let porta = config.web_port;
    let usar_ip = std::rc::Rc::new(std::cell::Cell::new(nome_do_pc().is_none()));
    let mostrar = {
        let (mut saida, mut qr_frame, mut but_troca) =
            (saida.clone(), qr_frame.clone(), but_troca.clone());
        let (input_codigo, usar_ip) = (input_codigo.clone(), usar_ip.clone());
        move |ligada: bool| {
            qr_frame.set_image(None::<PngImage>);
            saida.set_value("");
            but_troca.deactivate();
            if ligada {
                let ip = ip_local().map(|i| i.to_string());
                let host = if usar_ip.get() {
                    ip.or_else(nome_do_pc)
                } else {
                    nome_do_pc().or(ip)
                };
                if let Some(host) = host {
                    let base = format!("http://{host}:{porta}");
                    saida.set_value(&base);
                    let codigo = percent_encoding::utf8_percent_encode(
                        &input_codigo.value(),
                        percent_encoding::NON_ALPHANUMERIC,
                    )
                    .to_string();
                    qr_frame.set_image(qr_png(&format!("{base}/?access_code={codigo}"), 224));
                }
                but_troca.set_label(if usar_ip.get() {
                    "Usar o nome do PC"
                } else {
                    "Não abriu? Usar o número do PC"
                });
                if nome_do_pc().is_some() {
                    but_troca.activate();
                }
            }
            qr_frame.redraw();
            if let Some(mut pai) = qr_frame.window() {
                pai.redraw();
            }
        }
    };
    {
        let mut mostrar = mostrar.clone();
        mostrar(false);
        but_troca.set_callback(move |_| {
            usar_ip.set(!usar_ip.get());
            mostrar(true);
        });
    }

    let mut weylus = crate::weylus::Weylus::new();
    let mut ligada = false;
    let auto_start = config.auto_start;
    let mut mostrar = mostrar;

    let mut toggle_server = move |but: &mut Button| {
        if ligada {
            weylus.stop();
            ligada = false;
            but.set_label("Ligar");
            estado.set_label("Desligada");
        } else {
            let codigo = input_codigo.value();
            if codigo.trim().is_empty() {
                error!("Escreva um código antes de ligar. Sem ele, qualquer aparelho da rede poderia mexer no PC.");
                return;
            }
            config.access_code = Some(codigo);
            config.auto_start = check_auto.is_checked();
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            {
                config.try_nvenc = check_nvenc.is_checked();
            }
            if !weylus.start(&config, |message| match message {
                UInputInaccessible => {
                    warn!(std::include_str!("strings/uinput_error.txt"))
                }
            }) {
                estado.set_label("Não consegui ligar. Veja os avisos abaixo.");
                return;
            }
            ligada = true;
            write_config(&config);
            but.set_label("Desligar");
            estado.set_label("Ligada e esperando o iPad");
        }
        mostrar(ligada);
    };

    if auto_start {
        toggle_server(&mut but_toggle);
    }
    but_toggle.set_callback(toggle_server);

    app.run().expect("Failed to run Gui!");
    #[cfg(target_os = "windows")]
    crate::input::autopilot_device_win::soltar_teclas();

    // TODO: Remove when https://github.com/fltk-rs/fltk-rs/issues/1480 is fixed
    // this is required to drop the callback and do a graceful shutdown of the web server
    but_toggle.set_callback(|_| ());
}

const BORDER: i32 = 30;
static WINCTX: Mutex<Option<InputAreaWindowContext>> = Mutex::new(None);

struct InputAreaWindowContext {
    win: Window,
    choice_mouse: Choice,
    choice_touch: Choice,
    choice_pen: Choice,
    workspaces: Vec<Rect>,
}

pub fn get_input_area(
    no_gui: bool,
    output_sender: std::sync::mpsc::Sender<crate::protocol::CustomInputAreas>,
) {
    // If no gui is running there is no event loop and windows can not be created.
    // That's why we initialize the fltk app here one the first call.
    if no_gui {
        static GUI_INITIALIZED: AtomicBool = AtomicBool::new(false);

        if !GUI_INITIALIZED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            std::thread::spawn(move || {
                let _app = App::default().with_scheme(fltk::app::AppScheme::Gtk);
                let mut winctx = create_custom_input_area_window();
                custom_input_area_window_handle_events(&mut winctx.win, output_sender.clone());
                show_overlay_window(&mut winctx);
                WINCTX.lock().unwrap().replace(winctx);
                loop {
                    // calling wait_for ensures that the fltk event loop keeps running even if
                    // there is no window shown
                    if let Err(err) = app::wait_for(1.0) {
                        warn!("Error waiting for fltk events: {err}.");
                    }
                }
            });
        } else {
            fltk::app::awake_callback(move || {
                let mut winctx = WINCTX.lock().unwrap();
                let winctx = winctx.as_mut().unwrap();
                custom_input_area_window_handle_events(&mut winctx.win, output_sender.clone());
                show_overlay_window(winctx);
            });
        }
    } else {
        fltk::app::awake_callback(move || {
            let mut winctx = WINCTX.lock().unwrap();
            if winctx.is_none() {
                winctx.replace(create_custom_input_area_window());
            }

            let winctx = winctx.as_mut().unwrap();
            custom_input_area_window_handle_events(&mut winctx.win, output_sender.clone());
            show_overlay_window(winctx);
        });
    }
}

fn create_custom_input_area_window() -> InputAreaWindowContext {
    let mut win = Window::default().with_size(600, 600).center_screen();
    win.make_resizable(true);
    win.set_border(false);
    win.set_frame(FrameType::FlatBox);
    win.set_color(fltk::enums::Color::from_rgb(240, 240, 240));
    let mut frame = Frame::default()
        .with_size(win.w() - 2 * BORDER, win.h() - 2 * BORDER)
        .center_of_parent()
        .with_label(
            "Press Enter to submit\ncurrent selection as\ncustom input area,\nEscape to abort.",
        );
    frame.set_label_type(LabelType::Normal);
    frame.set_label_size(20);
    frame.set_color(fltk::enums::Color::Black);
    frame.set_frame(FrameType::BorderFrame);
    frame.set_label_font(fltk::enums::Font::HelveticaBold);
    let width = 200;
    let height = 30;
    let padding = 10;
    let tool_tip = "Some systems may have the input device mapped to a specific screen, this screen has to be selected here. Otherwise input mapping will be wrong. Selecting None disables any mapping.";
    let mut choice_mouse = Choice::default()
        .with_size(width, height)
        .with_pos(padding, 4 * padding)
        .center_x(&frame)
        .with_id("choice_mouse")
        .with_label("Map Mouse from:");
    choice_mouse.set_tooltip(tool_tip);
    let mut choice_touch = Choice::default()
        .with_size(width, height)
        .below_of(&choice_mouse, padding)
        .with_id("choice_touch")
        .with_label("Map Touch from:");
    choice_touch.set_tooltip(tool_tip);
    let mut choice_pen = Choice::default()
        .with_size(width, height)
        .below_of(&choice_touch, padding)
        .with_id("choice_pen")
        .with_label("Map Pen from:");
    choice_pen.set_tooltip(tool_tip);

    frame.handle(|frame, event| match event {
        fltk::enums::Event::Push => {
            if app::event_clicks() {
                if let Some(mut win) = frame.window() {
                    win.fullscreen(!win.fullscreen_active());
                }
                true
            } else {
                false
            }
        }
        _ => false,
    });
    win.resize_callback(move |_win, _x, _y, w, h| {
        frame.resize(BORDER, BORDER, w - 2 * BORDER, h - 2 * BORDER)
    });
    win.end();
    InputAreaWindowContext {
        win,
        choice_mouse,
        choice_touch,
        choice_pen,
        workspaces: Vec::new(),
    }
}

fn custom_input_area_window_handle_events(
    win: &mut Window,
    sender: std::sync::mpsc::Sender<crate::protocol::CustomInputAreas>,
) {
    #[derive(Debug)]
    enum MouseFlags {
        All,
        Edge(bool, bool),
        Corner(bool, bool),
    }
    fn get_mouse_flags(win: &Window, x: i32, y: i32) -> MouseFlags {
        let dx0 = (win.x() - x).abs();
        let dy0 = (win.y() - y).abs();
        let dx1 = (win.x() + win.w() - x).abs();
        let dy1 = (win.y() + win.h() - y).abs();
        let dx = min(dx0, dx1);
        let dy = min(dy0, dy1);
        let d = min(dx, dy);
        if d <= BORDER {
            if dx <= BORDER && dy <= BORDER {
                MouseFlags::Corner(dx0 <= dx1, dy0 <= dy1)
            } else {
                MouseFlags::Edge(dx <= dy, if dx <= dy { dx0 <= dx1 } else { dy0 <= dy1 })
            }
        } else {
            MouseFlags::All
        }
    }
    fn get_screen_coords_from_event_coords(win: &Window, (x, y): (i32, i32)) -> (i32, i32) {
        (x + win.x(), y + win.y())
    }
    fn set_cursor(
        win: &mut Window,
        current_cursor: &mut fltk::enums::Cursor,
        flags: Option<MouseFlags>,
    ) {
        let cursor = match flags {
            Some(MouseFlags::All) => fltk::enums::Cursor::Move,
            Some(MouseFlags::Edge(bx, by)) => match (bx, by) {
                (true, true) => fltk::enums::Cursor::W,
                (true, false) => fltk::enums::Cursor::E,
                (false, true) => fltk::enums::Cursor::N,
                (false, false) => fltk::enums::Cursor::S,
            },
            Some(MouseFlags::Corner(bx, by)) => match (bx, by) {
                (true, true) => fltk::enums::Cursor::NWSE,
                (true, false) => fltk::enums::Cursor::NESW,
                (false, true) => fltk::enums::Cursor::NESW,
                (false, false) => fltk::enums::Cursor::NWSE,
            },
            None => fltk::enums::Cursor::Default,
        };
        if *current_cursor != cursor {
            *current_cursor = cursor;
            win.set_cursor(cursor);
        }
    }

    let mut drag_flags = MouseFlags::All;
    let mut current_cursor = fltk::enums::Cursor::Default;
    let mut x = 0;
    let mut y = 0;
    let mut win_x_drag_start = 0;
    let mut win_y_drag_start = 0;
    let mut win_w_drag_start = 0;
    let mut win_h_drag_start = 0;
    win.handle(move |win, event| {
        match event {
            fltk::enums::Event::Move => {
                let (x, y) = get_screen_coords_from_event_coords(&win, app::event_coords());
                let flags = get_mouse_flags(&win, x, y);
                set_cursor(win, &mut current_cursor, Some(flags));
                true
            }
            fltk::enums::Event::Leave => {
                win.set_cursor(fltk::enums::Cursor::Default);
                true
            }
            fltk::enums::Event::Push => {
                (x, y) = get_screen_coords_from_event_coords(&win, app::event_coords());
                win_x_drag_start = win.x();
                win_y_drag_start = win.y();
                win_w_drag_start = win.w();
                win_h_drag_start = win.h();
                drag_flags = get_mouse_flags(&win, x, y);
                true
            }
            fltk::enums::Event::Drag => {
                if win.opacity() == 1.0 {
                    win.set_opacity(0.5);
                }
                let (x_new, y_new) = get_screen_coords_from_event_coords(&win, app::event_coords());
                let dx = x_new - x;
                let dy = y_new - y;
                match drag_flags {
                    MouseFlags::All => win.set_pos(win_x_drag_start + dx, win_y_drag_start + dy),
                    MouseFlags::Edge(bx, by) => match (bx, by) {
                        (true, true) => win.resize(
                            win_x_drag_start + dx,
                            win_y_drag_start,
                            win_w_drag_start - dx,
                            win_h_drag_start,
                        ),
                        (true, false) => win.resize(
                            win_x_drag_start,
                            win_y_drag_start,
                            win_w_drag_start + dx,
                            win_h_drag_start,
                        ),
                        (false, true) => win.resize(
                            win_x_drag_start,
                            win_y_drag_start + dy,
                            win_w_drag_start,
                            win_h_drag_start - dy,
                        ),
                        (false, false) => win.resize(
                            win_x_drag_start,
                            win_y_drag_start,
                            win_w_drag_start,
                            win_h_drag_start + dy,
                        ),
                    },
                    MouseFlags::Corner(bx, by) => match (bx, by) {
                        (true, true) => win.resize(
                            win_x_drag_start + dx,
                            win_y_drag_start + dy,
                            win_w_drag_start - dx,
                            win_h_drag_start - dy,
                        ),

                        (true, false) => win.resize(
                            win_x_drag_start + dx,
                            win_y_drag_start,
                            win_w_drag_start - dx,
                            win_h_drag_start + dy,
                        ),
                        (false, true) => win.resize(
                            win_x_drag_start,
                            win_y_drag_start + dy,
                            win_w_drag_start + dx,
                            win_h_drag_start - dy,
                        ),
                        (false, false) => win.resize(
                            win_x_drag_start,
                            win_y_drag_start,
                            win_w_drag_start + dx,
                            win_h_drag_start + dy,
                        ),
                    },
                }
                true
            }
            fltk::enums::Event::Released => {
                if win.opacity() != 1.0 {
                    win.set_opacity(1.0);
                }
                true
            }
            fltk::enums::Event::KeyDown => match app::event_key() {
                fltk::enums::Key::Enter => {
                    fn relative_rect(win: &Window, workspace: &Rect) -> Rect {
                        // clamp rect to workspace and ensure it has non-zero area
                        let mut rect = crate::protocol::Rect {
                            x: (win.x() as f64 - workspace.x).min(workspace.w) / workspace.w,
                            y: (win.y() as f64 - workspace.y).min(workspace.h) / workspace.h,
                            w: win.w().max(1) as f64 / workspace.w,
                            h: win.h().max(1) as f64 / workspace.h,
                        };
                        rect.w = rect.w.min(1.0 - rect.x);
                        rect.h = rect.h.min(1.0 - rect.y);
                        rect
                    }
                    win.set_cursor(fltk::enums::Cursor::Default);
                    win.hide();
                    let mut areas = CustomInputAreas::default();
                    let workspaces = WINCTX.lock().unwrap().as_ref().unwrap().workspaces.clone();
                    for (name, area) in [
                        ("choice_mouse", &mut areas.mouse),
                        ("choice_touch", &mut areas.touch),
                        ("choice_pen", &mut areas.pen),
                    ] {
                        let c: Choice = fltk::app::widget_from_id(name).unwrap();
                        match c.value() {
                            0 => (),
                            v @ 1.. if (v as usize) <= workspaces.len() => {
                                let workspace = workspaces[v as usize - 1];
                                *area = Some(relative_rect(win, &workspace))
                            }
                            v => warn!("Unexpected value in {name}: {v}!"),
                        }
                    }
                    sender.send(areas).unwrap();
                    true
                }
                fltk::enums::Key::Escape => {
                    win.set_cursor(fltk::enums::Cursor::Default);
                    win.hide();
                    true
                }
                _ => false,
            },
            _ => false,
        }
    });
}

fn show_overlay_window(winctx: &mut InputAreaWindowContext) {
    let win = &mut winctx.win;
    if win.shown() {
        return;
    }
    let screens = fltk::app::Screen::all_screens();
    winctx.workspaces.clear();
    winctx.workspaces.push(get_full_workspace_rect());
    for screen in &screens {
        let fltk::draw::Rect { x, y, w, h } = screen.work_area();
        winctx.workspaces.push(Rect {
            x: x as f64,
            y: y as f64,
            w: w as f64,
            h: h as f64,
        });
    }
    for c in [
        &mut winctx.choice_mouse,
        &mut winctx.choice_touch,
        &mut winctx.choice_pen,
    ] {
        let v = c.value();
        c.clear();
        c.add_choice("None");
        c.add_choice("Full Workspace");
        for screen in &screens {
            c.add_choice(&format!(
                "Screen {n} at {w}x{h}+{x}+{y}",
                n = screen.n,
                w = screen.w(),
                h = screen.h(),
                x = screen.x(),
                y = screen.y()
            ));
        }
        if v >= 0 && (v as usize) < 2 + screens.len() {
            c.set_value(v);
        } else {
            c.set_value(0);
        }
    }
    if win.fullscreen_active() {
        win.set_size(600, 600);
        let n = win.screen_num();
        let screen = app::Screen::new(n).unwrap();
        win.set_pos(
            screen.x() + (screen.w() - 600) / 2,
            screen.y() + (screen.h() - 600) / 2,
        );
    }
    win.show();
    win.set_on_top();
    win.set_visible_focus();
}

pub fn get_full_workspace_rect() -> Rect {
    let mut rect = Rect::default();
    for screen in fltk::app::Screen::all_screens() {
        let fltk::draw::Rect { x, y, w, h } = screen.work_area();
        rect.x = (x as f64).min(rect.x);
        rect.y = (y as f64).min(rect.y);
        rect.w = ((x + w) as f64).max(rect.w);
        rect.h = ((y + h) as f64).max(rect.h);
    }
    rect
}
