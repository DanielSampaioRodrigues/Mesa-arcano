use winapi::shared::minwindef::DWORD;
use winapi::shared::windef::{HWND, POINT};
use winapi::um::processthreadsapi::GetCurrentThreadId;
use winapi::um::winuser::*;

use std::sync::Mutex;

use tracing::warn;

use crate::input::autopilot_device::AutoPilotDevice;
use crate::input::device::{InputDevice, InputDeviceType};
use crate::protocol::{
    Button, KeyboardEvent, KeyboardEventType, PointerEvent, PointerEventType, PointerType, WheelEvent,
};

use crate::capturable::{Capturable, Geometry};

fn send_vk(vk: u8, down: bool) {
    unsafe {
        let scan = MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u8;
        let flags = if down { 0 } else { KEYEVENTF_KEYUP };
        keybd_event(vk, scan, flags, 0);
    }
}

/// Janela principal a que pertence o que está neste ponto da tela.
fn janela_no_ponto(x: i32, y: i32) -> HWND {
    unsafe {
        let h = WindowFromPoint(POINT { x, y });
        if h.is_null() {
            h
        } else {
            GetAncestor(h, GA_ROOTOWNER)
        }
    }
}

/// Os atalhos vão para a janela ativa do PC. Antes de mandar, ativa o programa em que a pessoa
/// desenhou por último, para a letra não cair em outra janela. Devolve false se não conseguir.
fn ativar_janela(alvo: HWND) -> bool {
    unsafe {
        let ativa = || {
            let h = GetForegroundWindow();
            !h.is_null() && GetAncestor(h, GA_ROOTOWNER) == alvo
        };
        if ativa() {
            return true;
        }
        let nossa = GetCurrentThreadId();
        let outra = GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut());
        let ligou = outra != 0 && outra != nossa && AttachThreadInput(nossa, outra, 1) != 0;
        BringWindowToTop(alvo);
        SetForegroundWindow(alvo);
        if ligou {
            AttachThreadInput(nossa, outra, 0);
        }
        for _ in 0..20 {
            if ativa() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }
}

const MAX_DEDOS: usize = 5;

/// Teclas que o iPad apertou e ainda não soltou, para nenhuma ficar presa no PC.
static TECLAS_PRESAS: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Solta tudo o que o iPad deixou apertado. Chamada quando ele desconecta e ao fechar o programa.
pub fn soltar_teclas() {
    let presas = std::mem::take(&mut *TECLAS_PRESAS.lock().unwrap());
    for vk in presas {
        send_vk(vk, false);
    }
}

fn vk_da_tecla(event: &KeyboardEvent) -> Option<u8> {
    let vk = match event.key.as_str() {
        " " => VK_SPACE,
        "Control" => VK_CONTROL,
        "Shift" => VK_SHIFT,
        "Alt" => VK_MENU,
        "Meta" => VK_LWIN,
        _ => {
            let mut chars = event.key.encode_utf16();
            let (Some(c), None) = (chars.next(), chars.next()) else {
                return None;
            };
            let scan = unsafe { VkKeyScanW(c) };
            if scan == -1 {
                return None;
            }
            (scan & 0xff) as i32
        }
    };
    Some(vk as u8)
}

pub struct WindowsInput {
    capturable: Box<dyn Capturable>,
    autopilot_device: AutoPilotDevice,
    pointer_device_handle: *mut HSYNTHETICPOINTERDEVICE__,
    touch_device_handle: *mut HSYNTHETICPOINTERDEVICE__,
    // posição = número do dedo para o Windows (0 a 4); guarda o id do iPad e o último estado
    dedos: [Option<(i64, POINTER_TYPE_INFO)>; MAX_DEDOS],
    caneta_encostada: bool,
    avisou_toque: bool,
    janela_do_desenho: HWND,
    // o programa não pôde ser ativado: as teclas são descartadas
    bloqueado: bool,
}

impl WindowsInput {
    pub fn new(capturable: Box<dyn Capturable>) -> Self {
        unsafe {
            InitializeTouchInjection(5, TOUCH_FEEDBACK_DEFAULT);
            Self {
                capturable: capturable.clone(),
                autopilot_device: AutoPilotDevice::new(capturable),
                pointer_device_handle: CreateSyntheticPointerDevice(PT_PEN, 1, 1),
                touch_device_handle: CreateSyntheticPointerDevice(PT_TOUCH, 5, 1),
                dedos: [None; MAX_DEDOS],
                caneta_encostada: false,
                avisou_toque: false,
                janela_do_desenho: std::ptr::null_mut(),
                bloqueado: false,
            }
        }
    }
}

impl WindowsInput {
    /// Cada chamada ao Windows precisa trazer todos os dedos que estão na tela, com números
    /// pequenos e sem repetir o "encostou" de quem já estava encostado. Toque cancelado pelo
    /// iPad (palma da mão, por exemplo) tem que sair da tela; senão vira um dedo fantasma.
    fn send_touch(&mut self, event: &PointerEvent, x: i32, y: i32) {
        let atual = self
            .dedos
            .iter()
            .position(|d| matches!(d, Some((id, _)) if *id == event.pointer_id));
        const ENCOSTADO: u32 = POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
        let (posicao, flags) = match (&event.event_type, atual) {
            (PointerEventType::DOWN, None) if !self.caneta_encostada => {
                match self.dedos.iter().position(|d| d.is_none()) {
                    Some(livre) => (livre, POINTER_FLAG_DOWN | ENCOSTADO),
                    None => return,
                }
            }
            (PointerEventType::DOWN | PointerEventType::MOVE, Some(i)) => {
                (i, POINTER_FLAG_UPDATE | ENCOSTADO)
            }
            (PointerEventType::UP, Some(i)) => (i, POINTER_FLAG_UP),
            (
                PointerEventType::CANCEL | PointerEventType::LEAVE | PointerEventType::OUT,
                Some(i),
            ) => (i, POINTER_FLAG_UP | POINTER_FLAG_CANCELED),
            _ => return,
        };

        unsafe {
            let mut toque: POINTER_TOUCH_INFO = std::mem::zeroed();
            toque.pointerInfo.pointerType = PT_TOUCH;
            toque.pointerInfo.pointerId = posicao as u32;
            toque.pointerInfo.pointerFlags = flags;
            toque.pointerInfo.ptPixelLocation = POINT { x, y };
            toque.touchFlags = TOUCH_FLAG_NONE;
            toque.touchMask = TOUCH_MASK_PRESSURE;
            toque.pressure = 512;
            let mut info = POINTER_TYPE_INFO {
                type_: PT_TOUCH,
                u: std::mem::zeroed(),
            };
            *info.u.touchInfo_mut() = toque;
            self.dedos[posicao] = Some((event.pointer_id, info));
            self.injetar_dedos();

            if flags & POINTER_FLAG_UP != 0 {
                self.dedos[posicao] = None;
            } else if let Some((_, info)) = &mut self.dedos[posicao] {
                info.u.touchInfo_mut().pointerInfo.pointerFlags = POINTER_FLAG_UPDATE | ENCOSTADO;
            }
        }
    }

    fn injetar_dedos(&mut self) {
        let todos: Vec<POINTER_TYPE_INFO> =
            self.dedos.iter().flatten().map(|(_, info)| *info).collect();
        if todos.is_empty() {
            return;
        }
        let ok = unsafe {
            InjectSyntheticPointerInput(self.touch_device_handle, todos.as_ptr(), todos.len() as u32)
        };
        if ok == 0 && !self.avisou_toque {
            self.avisou_toque = true;
            warn!(
                "O Windows recusou um toque dos dedos: {}",
                std::io::Error::last_os_error()
            );
        }
    }

    /// Tira da tela todos os dedos. Usada quando a caneta encosta e quando o iPad desconecta.
    fn soltar_dedos(&mut self) {
        for (_, info) in self.dedos.iter_mut().flatten() {
            unsafe {
                info.u.touchInfo_mut().pointerInfo.pointerFlags =
                    POINTER_FLAG_UP | POINTER_FLAG_CANCELED;
            }
        }
        self.injetar_dedos();
        self.dedos = [None; MAX_DEDOS];
    }
}

impl Drop for WindowsInput {
    fn drop(&mut self) {
        self.soltar_dedos();
        soltar_teclas();
        unsafe {
            DestroySyntheticPointerDevice(self.pointer_device_handle);
            DestroySyntheticPointerDevice(self.touch_device_handle);
        }
    }
}

impl InputDevice for WindowsInput {
    fn send_wheel_event(&mut self, event: &WheelEvent) {
        unsafe { mouse_event(MOUSEEVENTF_WHEEL, 0, 0, event.dy as DWORD, 0) };
    }

    fn send_pointer_event(&mut self, event: &PointerEvent) {
        if let Err(err) = self.capturable.before_input() {
            warn!("Failed to activate window, sending no input ({})", err);
            return;
        }
        let Geometry::VirtualScreen(offset_x, offset_y, width, height, left, top) =
            self.capturable.geometry().unwrap()
        else {
            unreachable!()
        };

        let (x, y) = (
            (event.x * width as f64) as i32 + offset_x,
            (event.y * height as f64) as i32 + offset_y,
        );
        if let PointerEventType::DOWN = event.event_type {
            // left/top: posição do monitor na área de trabalho, com todos os monitores
            self.janela_do_desenho = janela_no_ponto(
                (event.x * width as f64) as i32 + left,
                (event.y * height as f64) as i32 + top,
            );
        }
        let mut pointer_flags = match event.event_type {
            PointerEventType::DOWN => {
                POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT | POINTER_FLAG_DOWN
            }
            PointerEventType::MOVE | PointerEventType::OVER | PointerEventType::ENTER => {
                POINTER_FLAG_INRANGE | POINTER_FLAG_UPDATE
            }
            PointerEventType::UP => POINTER_FLAG_UP,
            PointerEventType::CANCEL | PointerEventType::LEAVE | PointerEventType::OUT => {
                POINTER_FLAG_INRANGE | POINTER_FLAG_UPDATE | POINTER_FLAG_CANCELED
            }
        };
        let button_change_type = match event.buttons {
            Button::PRIMARY => {
                pointer_flags |= POINTER_FLAG_INCONTACT;
                POINTER_CHANGE_FIRSTBUTTON_DOWN
            }
            Button::SECONDARY => POINTER_CHANGE_SECONDBUTTON_DOWN,
            Button::AUXILARY => POINTER_CHANGE_THIRDBUTTON_DOWN,
            Button::NONE => POINTER_CHANGE_NONE,
            _ => POINTER_CHANGE_NONE,
        };
        if event.is_primary {
            pointer_flags |= POINTER_FLAG_PRIMARY;
        }
        match event.pointer_type {
            PointerType::Pen => {
                match event.event_type {
                    PointerEventType::DOWN => {
                        self.caneta_encostada = true;
                        self.soltar_dedos();
                    }
                    PointerEventType::UP
                    | PointerEventType::CANCEL
                    | PointerEventType::LEAVE
                    | PointerEventType::OUT => self.caneta_encostada = false,
                    _ => {}
                }
                unsafe {
                    let mut pointer_type_info = POINTER_TYPE_INFO {
                        type_: PT_PEN,
                        u: std::mem::zeroed(),
                    };
                    *pointer_type_info.u.penInfo_mut() = POINTER_PEN_INFO {
                        pointerInfo: POINTER_INFO {
                            pointerType: PT_PEN,
                            pointerId: event.pointer_id as u32,
                            frameId: 0,
                            pointerFlags: pointer_flags,
                            sourceDevice: 0 as *mut winapi::ctypes::c_void, //maybe use syntheticPointerDeviceHandle here but works with 0
                            hwndTarget: 0 as HWND,
                            ptPixelLocation: POINT { x: x, y: y },
                            ptHimetricLocation: POINT { x: 0, y: 0 },
                            ptPixelLocationRaw: POINT { x: x, y: y },
                            ptHimetricLocationRaw: POINT { x: 0, y: 0 },
                            dwTime: 0,
                            historyCount: 1,
                            InputData: 0,
                            dwKeyStates: 0,
                            PerformanceCount: 0,
                            ButtonChangeType: button_change_type,
                        },
                        penFlags: PEN_FLAG_NONE,
                        penMask: PEN_MASK_PRESSURE
                            | PEN_MASK_ROTATION
                            | PEN_MASK_TILT_X
                            | PEN_MASK_TILT_Y,
                        pressure: (event.pressure * 1024f64) as u32,
                        rotation: event.twist as u32,
                        tiltX: event.tilt_x,
                        tiltY: event.tilt_y,
                    };
                    InjectSyntheticPointerInput(self.pointer_device_handle, &pointer_type_info, 1);
                }
            }
            PointerType::Touch => self.send_touch(event, x, y),
            PointerType::Mouse => {
                let mut dw_flags = 0;

                let (screen_x, screen_y) = (
                    (event.x * width as f64) as i32 + left,
                    (event.y * height as f64) as i32 + top,
                );

                match event.event_type {
                    PointerEventType::DOWN => match event.buttons {
                        Button::PRIMARY => {
                            dw_flags |= MOUSEEVENTF_LEFTDOWN;
                        }
                        Button::SECONDARY => {
                            dw_flags |= MOUSEEVENTF_RIGHTDOWN;
                        }
                        Button::AUXILARY => {
                            dw_flags |= MOUSEEVENTF_MIDDLEDOWN;
                        }
                        _ => {}
                    },
                    PointerEventType::MOVE | PointerEventType::OVER | PointerEventType::ENTER => {
                        unsafe { SetCursorPos(screen_x, screen_y) };
                    }
                    PointerEventType::UP => match event.button {
                        Button::PRIMARY => {
                            dw_flags |= MOUSEEVENTF_LEFTUP;
                        }
                        Button::SECONDARY => {
                            dw_flags |= MOUSEEVENTF_RIGHTUP;
                        }
                        Button::AUXILARY => {
                            dw_flags |= MOUSEEVENTF_MIDDLEUP;
                        }
                        _ => {}
                    },
                    PointerEventType::CANCEL | PointerEventType::LEAVE | PointerEventType::OUT => {
                        dw_flags |= MOUSEEVENTF_LEFTUP;
                    }
                }
                unsafe { mouse_event(dw_flags, 0 as u32, 0 as u32, 0, 0) };
            }
            PointerType::Unknown => todo!(),
        }
    }

    fn send_keyboard_event(&mut self, event: &KeyboardEvent) {
        if let KeyboardEventType::DOWN = event.event_type {
            let alvo = self.janela_do_desenho;
            let antes = self.bloqueado;
            self.bloqueado =
                !alvo.is_null() && unsafe { IsWindow(alvo) } != 0 && !ativar_janela(alvo);
            if self.bloqueado && !antes {
                warn!("Não consegui ativar o programa do desenho. Toque nele com a caneta e tente de novo.");
            }
        }
        // O "soltou" sempre passa, para nenhuma tecla ficar presa.
        if self.bloqueado && !matches!(event.event_type, KeyboardEventType::UP) {
            return;
        }
        if let Some(vk) = vk_da_tecla(event) {
            let mut presas = TECLAS_PRESAS.lock().unwrap();
            presas.retain(|t| *t != vk);
            if let KeyboardEventType::DOWN = event.event_type {
                presas.push(vk);
            }
        }
        // O autopilot manda letras como texto Unicode, e aí atalhos como Ctrl+Z não são
        // reconhecidos. Aqui a letra vai como tecla de verdade, no layout do teclado do PC.
        let mut chars = event.key.encode_utf16();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            if event.code != "Space" {
                let scan = unsafe { VkKeyScanW(c) };
                // byte alto: modificadores exigidos (1 = Shift); outros ficam com o autopilot
                if scan != -1 && (scan >> 8) & !1 == 0 {
                    let vk = (scan & 0xff) as u8;
                    let shift = (scan >> 8) & 1 == 1 && !event.shift;
                    match event.event_type {
                        KeyboardEventType::DOWN => {
                            if shift {
                                send_vk(VK_SHIFT as u8, true);
                            }
                            send_vk(vk, true);
                        }
                        KeyboardEventType::UP => {
                            send_vk(vk, false);
                            if shift {
                                send_vk(VK_SHIFT as u8, false);
                            }
                        }
                        KeyboardEventType::REPEAT => send_vk(vk, true),
                    }
                    return;
                }
            }
        }
        self.autopilot_device.send_keyboard_event(event);
    }

    fn set_capturable(&mut self, capturable: Box<dyn Capturable>) {
        self.capturable = capturable;
    }

    fn device_type(&self) -> InputDeviceType {
        InputDeviceType::WindowsInput
    }
}
