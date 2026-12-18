//! Atajo push-to-talk.
//!
//! `Detector` es la máquina de estados, sin nada de Win32, para poder testearla.
//! La alimenta Raw Input, en el submódulo `windows`.
//!
//! Los atajos de solo modificadores y teclas F no se tragan: le siguen llegando a la
//! app activa. Por eso, si mientras el atajo está apretado se toca cualquier otra tecla
//! (`Ctrl+Shift+T`, `Ctrl+Shift+←`...), el dictado se cancela.
//!
//! Un atajo con una tecla común (`Ctrl+Espacio`, `Alt+D`) además se reserva con
//! `RegisterHotKey`, para que la app activa no la reciba; Raw Input la sigue viendo y
//! se usa igual para saber cuándo se suelta.
//!
//! Con manos libres, un toque corto (que si no se descartaría) deja grabando sin
//! tener que mantener nada: el próximo toque termina y `Esc` cancela.
//!
//! Puede haber un segundo atajo, opcional, que dicta traduciendo al inglés (`Atajos`).

// Fuera de Windows todavía no hay nada que alimente al detector (Fase 3).
#![cfg_attr(not(windows), allow(dead_code))]

use std::time::{Duration, Instant};

use serde::Serialize;

/// Códigos de tecla virtual de Windows, que distinguen izquierda y derecha.
pub mod vk {
    pub const ESCAPE: u32 = 0x1B;
    pub const LSHIFT: u32 = 0xA0;
    pub const LCONTROL: u32 = 0xA2;
}

/// Atajo por defecto: `Ctrl` + `Shift` izquierdos.
pub const ATAJO_POR_DEFECTO: [u32; 2] = [vk::LCONTROL, vk::LSHIFT];

/// Teclas que se pueden usar en un atajo: `Ctrl`, `Shift` y `Alt` de cada lado,
/// F1–F24 y las teclas comunes (ver `tecla_comun`). `Win` no, porque Raw Input no puede
/// evitar que abra el menú Inicio.
pub fn tecla_permitida(codigo: u32) -> bool {
    matches!(codigo, 0xA0..=0xA5 | 0x70..=0x87) || tecla_comun(codigo)
}

/// Espacio, números y letras. Solo van con `Ctrl` o `Alt` y se reservan con
/// `RegisterHotKey`: si no, se escribirían en la app mientras se dicta.
pub fn tecla_comun(codigo: u32) -> bool {
    matches!(codigo, 0x20 | 0x30..=0x39 | 0x41..=0x5A)
}

const VK_V: u32 = 0x56;

fn es_ctrl(t: u32) -> bool {
    matches!(t, 0xA2 | 0xA3)
}

fn es_alt(t: u32) -> bool {
    matches!(t, 0xA4 | 0xA5)
}

fn es_shift(t: u32) -> bool {
    matches!(t, 0xA0 | 0xA1)
}

pub fn atajo_valido(teclas: &[u32]) -> bool {
    let mut unicas = teclas.to_vec();
    unicas.sort_unstable();
    unicas.dedup();
    let comunes: Vec<u32> = teclas.iter().copied().filter(|&t| tecla_comun(t)).collect();
    let con_ctrl = teclas.iter().any(|&t| es_ctrl(t));
    let comun_ok = match comunes[..] {
        [] => true,
        // `Ctrl+V` (y `Ctrl+Shift+V`) los usa Wister para pegar: si los reservara, se
        // tragaría su propio pegado.
        [VK_V] if con_ctrl => false,
        [_] => con_ctrl || teclas.iter().any(|&t| es_alt(t)),
        _ => false,
    };
    (1..=4).contains(&teclas.len())
        && unicas.len() == teclas.len()
        && teclas.iter().all(|&t| tecla_permitida(t))
        && comun_ok
}

/// Modificadores y tecla para `RegisterHotKey`, si el atajo tiene una tecla común.
/// `RegisterHotKey` no distingue lados: con `Ctrl izq. + Espacio` también reserva
/// `Ctrl der. + Espacio`.
pub fn combinacion_reservable(teclas: &[u32]) -> Option<(u32, u32)> {
    const MOD_ALT: u32 = 0x1;
    const MOD_CONTROL: u32 = 0x2;
    const MOD_SHIFT: u32 = 0x4;
    let tecla = teclas.iter().copied().find(|&t| tecla_comun(t))?;
    let mut mods = 0;
    for &t in teclas {
        if es_alt(t) {
            mods |= MOD_ALT;
        } else if es_ctrl(t) {
            mods |= MOD_CONTROL;
        } else if es_shift(t) {
            mods |= MOD_SHIFT;
        }
    }
    Some((mods, tecla))
}

/// Por debajo de esto se considera un toque accidental.
pub const DURACION_MINIMA: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "tipo", rename_all = "snake_case")]
pub enum Evento {
    /// Se apretaron todas las teclas del atajo: empezar a grabar.
    Inicio,
    /// Fue un toque corto con manos libres: seguir grabando hasta el próximo toque.
    ManosLibres,
    /// Se soltó el atajo después de al menos `DURACION_MINIMA`, o se volvió a tocar
    /// con manos libres: transcribir.
    Fin { ms: u64 },
    /// Se tocó otra tecla o fue un toque corto: descartar lo grabado.
    Cancelado { motivo: Motivo },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Motivo {
    OtraTecla,
    ToqueCorto,
}

#[derive(Debug)]
enum Estado {
    Reposo,
    Activo {
        desde: Instant,
    },
    /// Grabando con manos libres, con el atajo ya suelto.
    ManosLibres {
        desde: Instant,
    },
    /// Cancelado (o terminado con manos libres) mientras el atajo sigue apretado: esperar a que se suelte.
    Cancelado,
}

#[derive(Debug)]
pub struct Detector {
    teclas: Vec<u32>,
    manos_libres: bool,
    apretadas: Vec<bool>,
    estado: Estado,
}

impl Detector {
    pub fn new(teclas: &[u32], manos_libres: bool) -> Self {
        Self {
            teclas: teclas.to_vec(),
            manos_libres,
            apretadas: vec![false; teclas.len()],
            estado: Estado::Reposo,
        }
    }

    /// El mismo atajo, empezando de cero.
    fn reiniciado(&self) -> Self {
        Self::new(&self.teclas, self.manos_libres)
    }

    fn todas_apretadas(&self) -> bool {
        self.apretadas.iter().all(|&a| a)
    }

    /// Si queda alguna tecla del atajo apretada, hay que esperar a que se suelte antes
    /// de poder volver a empezar.
    fn despues_de_terminar(&self) -> Estado {
        if self.apretadas.iter().any(|&a| a) {
            Estado::Cancelado
        } else {
            Estado::Reposo
        }
    }

    /// Procesa una tecla. `ahora` se pasa desde afuera para poder testear los tiempos.
    pub fn tecla(&mut self, codigo: u32, abajo: bool, ahora: Instant) -> Option<Evento> {
        let Some(i) = self.teclas.iter().position(|&t| t == codigo) else {
            return self.otra_tecla(codigo, abajo);
        };
        // Las repeticiones automáticas llegan como más keydown: se ignoran.
        if self.apretadas[i] == abajo {
            return None;
        }
        self.apretadas[i] = abajo;

        match (&self.estado, abajo) {
            (Estado::Reposo, true) if self.todas_apretadas() => {
                self.estado = Estado::Activo { desde: ahora };
                Some(Evento::Inicio)
            }
            (Estado::Activo { desde }, false) => {
                let desde = *desde;
                let duracion = ahora.saturating_duration_since(desde);
                self.estado = Estado::Reposo;
                Some(if duracion < DURACION_MINIMA {
                    if self.manos_libres {
                        // Las demás teclas del atajo se van a soltar enseguida: el
                        // próximo toque se reconoce cuando estén todas apretadas otra vez.
                        self.estado = Estado::ManosLibres { desde };
                        Evento::ManosLibres
                    } else {
                        Evento::Cancelado {
                            motivo: Motivo::ToqueCorto,
                        }
                    }
                } else {
                    Evento::Fin {
                        ms: duracion.as_millis() as u64,
                    }
                })
            }
            (Estado::ManosLibres { desde }, true) if self.todas_apretadas() => {
                let ms = ahora.saturating_duration_since(*desde).as_millis() as u64;
                self.estado = Estado::Cancelado;
                Some(Evento::Fin { ms })
            }
            (Estado::Cancelado, false) => {
                self.estado = Estado::Reposo;
                None
            }
            _ => None,
        }
    }

    fn otra_tecla(&mut self, codigo: u32, abajo: bool) -> Option<Evento> {
        if !abajo {
            return None;
        }
        match self.estado {
            Estado::Activo { .. } => self.estado = Estado::Cancelado,
            // Con manos libres se puede seguir usando el teclado: solo `Esc` cancela.
            Estado::ManosLibres { .. } if codigo == vk::ESCAPE => {
                self.estado = self.despues_de_terminar()
            }
            _ => return None,
        }
        Some(Evento::Cancelado {
            motivo: Motivo::OtraTecla,
        })
    }
}

/// Cuál de los dos atajos generó un evento.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cual {
    Dictar,
    /// Dictar traduciendo al inglés.
    Traducir,
}

/// Los dos atajos. Cada tecla va a los dos detectores: si comparten teclas (por ejemplo
/// `Ctrl+Shift` y `Ctrl+Shift+Alt`), al completar el más largo el más corto ve una tecla
/// de más y se cancela, así que gana el que se completó.
#[derive(Debug)]
pub struct Atajos {
    dictar: Detector,
    /// `None` si no hay atajo para traducir.
    traducir: Option<Detector>,
}

impl Atajos {
    pub fn new(dictar: &[u32], traducir: &[u32], manos_libres: bool) -> Self {
        Self {
            dictar: Detector::new(dictar, manos_libres),
            traducir: (!traducir.is_empty()).then(|| Detector::new(traducir, manos_libres)),
        }
    }

    fn reiniciados(&self) -> Self {
        Self {
            dictar: self.dictar.reiniciado(),
            traducir: self.traducir.as_ref().map(Detector::reiniciado),
        }
    }

    /// Si la configuración es la misma (para no cortar un dictado con manos libres).
    fn iguales(&self, dictar: &[u32], traducir: &[u32], manos_libres: bool) -> bool {
        self.dictar.teclas == dictar
            && self.dictar.manos_libres == manos_libres
            && self.traducir.as_ref().map_or(&[][..], |d| &d.teclas[..]) == traducir
    }

    /// Si el atajo tiene `Alt` (ver `windows::enmascarar_alt`).
    pub fn tiene_alt(&self, cual: Cual) -> bool {
        let detector = match cual {
            Cual::Dictar => Some(&self.dictar),
            Cual::Traducir => self.traducir.as_ref(),
        };
        detector.is_some_and(|d| d.teclas.iter().any(|&t| es_alt(t)))
    }

    /// Los eventos que genera una tecla, en orden: primero el del atajo principal, así un
    /// `Cancelado` llega antes que el `Inicio` del otro.
    pub fn tecla(&mut self, codigo: u32, abajo: bool, ahora: Instant) -> Vec<(Cual, Evento)> {
        let dictar = self
            .dictar
            .tecla(codigo, abajo, ahora)
            .map(|e| (Cual::Dictar, e));
        let traducir = self
            .traducir
            .as_mut()
            .and_then(|d| d.tecla(codigo, abajo, ahora))
            .map(|e| (Cual::Traducir, e));
        dictar.into_iter().chain(traducir).collect()
    }
}

/// El atajo para traducir no puede ser igual al principal (nunca se sabría cuál es).
pub fn atajo_traducir_valido(traducir: &[u32], dictar: &[u32]) -> bool {
    let ordenado = |t: &[u32]| {
        let mut v = t.to_vec();
        v.sort_unstable();
        v
    };
    traducir.is_empty() || (atajo_valido(traducir) && ordenado(traducir) != ordenado(dictar))
}

#[cfg(windows)]
pub use windows::{configurar, escuchar, pausar};

#[cfg(windows)]
mod windows {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use anyhow::{bail, Context, Result};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, SendInput, UnregisterHotKey, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_KEYUP,
    };
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
        RAWINPUTHEADER, RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEKEYBOARD,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetMessageW, PostThreadMessageW, TranslateMessage, MSG,
        RI_KEY_BREAK, RI_KEY_E0, WM_APP, WM_HOTKEY, WM_INPUT,
    };

    use super::{combinacion_reservable, Atajos, Cual, Evento};

    struct Atajo {
        detector: Mutex<Atajos>,
        enviar: Box<dyn Fn(Cual, Evento) + Send + Sync>,
    }

    static ATAJO: OnceLock<Atajo> = OnceLock::new();
    static PAUSADO: AtomicBool = AtomicBool::new(false);

    /// El hilo del atajo: `RegisterHotKey` asocia la combinación al hilo que la registra,
    /// así que las reservas se le piden a él con `WM_RESERVAR`.
    static HILO: OnceLock<u32> = OnceLock::new();
    static RESPUESTA: Mutex<Option<mpsc::Sender<Result<(), String>>>> = Mutex::new(None);
    /// Un pedido de reserva por vez.
    static PEDIDOS: Mutex<()> = Mutex::new(());
    const WM_RESERVAR: u32 = WM_APP + 1;
    const ID_DICTAR: i32 = 1;
    const ID_TRADUCIR: i32 = 2;

    /// Cambia el atajo sin reiniciar la escucha. Si no cambió nada, no hace nada: así
    /// guardar otra opción no corta un dictado con manos libres. Si la combinación nueva
    /// no se puede reservar (la usa otro programa), deja la anterior y devuelve el error.
    pub fn configurar(teclas: &[u32], traducir: &[u32], manos_libres: bool) -> Result<(), String> {
        let Some(atajo) = ATAJO.get() else {
            return Ok(());
        };
        let anterior = {
            let Ok(mut d) = atajo.detector.lock() else {
                return Ok(());
            };
            if d.iguales(teclas, traducir, manos_libres) {
                return Ok(());
            }
            std::mem::replace(&mut *d, Atajos::new(teclas, traducir, manos_libres))
        };
        if let Err(e) = pedir_reserva() {
            if let Ok(mut d) = atajo.detector.lock() {
                *d = anterior;
            }
            if let Err(e) = pedir_reserva() {
                log::warn!("{e}");
            }
            return Err(e);
        }
        Ok(())
    }

    /// Con el atajo en pausa no se dispara nada (la configuración está capturando uno
    /// nuevo) y la combinación no queda reservada, para poder volver a elegirla.
    pub fn pausar(pausado: bool) {
        PAUSADO.store(pausado, Ordering::Relaxed);
        // Al volver se arranca de cero: lo que se apretó durante la pausa no cuenta.
        if !pausado {
            if let Some(atajo) = ATAJO.get() {
                if let Ok(mut d) = atajo.detector.lock() {
                    *d = d.reiniciados();
                }
            }
        }
        if let Err(e) = pedir_reserva() {
            log::warn!("{e}");
        }
    }

    /// Le pide al hilo del atajo que reserve las combinaciones actuales y espera la respuesta.
    fn pedir_reserva() -> Result<(), String> {
        // Si el hilo todavía no arrancó, va a reservar lo que haya cuando arranque.
        let Some(&hilo) = HILO.get() else {
            return Ok(());
        };
        let _turno = PEDIDOS.lock();
        let (tx, rx) = mpsc::channel();
        if let Ok(mut r) = RESPUESTA.lock() {
            *r = Some(tx);
        }
        if unsafe { PostThreadMessageW(hilo, WM_RESERVAR, 0, 0) } == 0 {
            return Err("no se pudo avisarle al hilo del atajo".into());
        }
        rx.recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|_| Err("el hilo del atajo no respondió".into()))
    }

    /// Reserva con `RegisterHotKey` los atajos que tienen una tecla común, para que la app
    /// activa no la reciba. Se llama siempre desde el hilo del atajo.
    unsafe fn reservar() -> Result<(), String> {
        UnregisterHotKey(std::ptr::null_mut(), ID_DICTAR);
        UnregisterHotKey(std::ptr::null_mut(), ID_TRADUCIR);
        if PAUSADO.load(Ordering::Relaxed) {
            return Ok(());
        }
        let Some((dictar, traducir)) = ATAJO.get().and_then(|a| {
            let d = a.detector.lock().ok()?;
            Some((
                d.dictar.teclas.clone(),
                d.traducir
                    .as_ref()
                    .map(|t| t.teclas.clone())
                    .unwrap_or_default(),
            ))
        }) else {
            return Ok(());
        };
        // Se intentan los dos aunque uno falle: al arrancar, mejor reservar lo que se pueda.
        let mut resultado = Ok(());
        for (id, teclas, cual) in [
            (ID_DICTAR, dictar, "el atajo"),
            (ID_TRADUCIR, traducir, "el atajo para traducir"),
        ] {
            if let Some((mods, tecla)) = combinacion_reservable(&teclas) {
                if RegisterHotKey(std::ptr::null_mut(), id, mods, tecla) == 0 && resultado.is_ok() {
                    resultado = Err(format!(
                        "La combinación de {cual} ya la usa otro programa o Windows: elegí otra."
                    ));
                }
            }
        }
        resultado
    }

    /// Escucha el teclado con Raw Input en un hilo propio y le pasa cada evento del
    /// atajo a `enviar`.
    ///
    /// No se usa un hook `WH_KEYBOARD_LL`: los hooks forman una cadena y cualquier
    /// programa con un hook más nuevo que no llame a `CallNextHookEx` deja a los demás
    /// sin teclas. En una PC de prueba, algún programa (NVIDIA App, Steam, ChatGPT...)
    /// se comía `Ctrl` y `Shift` así. Raw Input recibe una copia de todo lo que llega
    /// al sistema y nadie puede interponerse.
    pub fn escuchar(
        teclas: &[u32],
        traducir: &[u32],
        manos_libres: bool,
        enviar: impl Fn(Cual, Evento) + Send + Sync + 'static,
    ) -> Result<()> {
        let atajo = Atajo {
            detector: Mutex::new(Atajos::new(teclas, traducir, manos_libres)),
            enviar: Box::new(enviar),
        };
        if ATAJO.set(atajo).is_err() {
            bail!("el atajo de teclado ya estaba instalado");
        }
        std::thread::Builder::new()
            .name("wister-atajo".into())
            .spawn(|| unsafe {
                if let Err(e) = registrar() {
                    log::error!("{e:#}");
                    return;
                }
                // La cola de mensajes del hilo ya existe (la creó la ventana): desde acá
                // se le pueden pedir reservas.
                let _ = HILO.set(GetCurrentThreadId());
                if let Err(e) = reservar() {
                    log::warn!(
                        "{e} (el atajo anda igual, pero la app activa también recibe la tecla)"
                    );
                }
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.message == WM_RESERVAR {
                        let resultado = reservar();
                        match RESPUESTA.lock().ok().and_then(|mut r| r.take()) {
                            Some(tx) => {
                                let _ = tx.send(resultado);
                            }
                            None => {
                                if let Err(e) = resultado {
                                    log::warn!("{e}");
                                }
                            }
                        }
                        continue;
                    }
                    if msg.message == WM_HOTKEY {
                        combinacion_apretada(msg.wParam as i32);
                    }
                    if msg.message == WM_INPUT {
                        procesar(msg.lParam as HRAWINPUT);
                    }
                    // DefWindowProc tiene que ver el WM_INPUT para liberar sus datos.
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            })
            .context("no se pudo crear el hilo del atajo")?;
        Ok(())
    }

    unsafe fn registrar() -> Result<()> {
        let wide: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // Ventana oculta: RIDEV_INPUTSINK necesita una ventana destino, y con una de
        // "solo mensajes" (HWND_MESSAGE) no siempre llega la entrada.
        let ventana: HWND = CreateWindowExW(
            0,
            wide.as_ptr(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        );
        if ventana.is_null() {
            bail!("no se pudo crear la ventana del atajo");
        }
        // Reemplaza el registro de teclado que hace tao (solo con la app en primer
        // plano y para eventos que no usamos); Windows admite uno por proceso.
        let teclado = RAWINPUTDEVICE {
            usUsagePage: 0x01, // Generic Desktop
            usUsage: 0x06,     // Keyboard
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: ventana,
        };
        if RegisterRawInputDevices(&teclado, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32) == 0 {
            bail!("no se pudo registrar el teclado con Raw Input");
        }
        Ok(())
    }

    unsafe fn procesar(datos: HRAWINPUT) {
        let Some(atajo) = ATAJO.get() else {
            return;
        };
        if PAUSADO.load(Ordering::Relaxed) {
            return;
        }
        let mut entrada: RAWINPUT = std::mem::zeroed();
        let mut tam = std::mem::size_of::<RAWINPUT>() as u32;
        let leidos = GetRawInputData(
            datos,
            RID_INPUT,
            &mut entrada as *mut _ as *mut _,
            &mut tam,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        );
        if leidos == u32::MAX || entrada.header.dwType != RIM_TYPEKEYBOARD {
            return;
        }
        // Las teclas inyectadas con SendInput (por ejemplo, nuestro propio Ctrl+V)
        // llegan sin dispositivo.
        if entrada.header.hDevice.is_null() {
            return;
        }
        let teclado = entrada.data.keyboard;
        let Some(codigo) = tecla_con_lado(teclado.VKey, teclado.MakeCode, teclado.Flags) else {
            return;
        };
        let abajo = teclado.Flags as u32 & RI_KEY_BREAK == 0;
        alimentar(atajo, codigo, abajo);
    }

    /// Una combinación reservada con `RegisterHotKey` se apretó. Windows se traga la tecla
    /// común también para Raw Input (solo llega cuando se suelta), así que este aviso hace
    /// de tecla apretada. Las repeticiones automáticas también avisan: el detector las ignora.
    fn combinacion_apretada(id: i32) {
        let Some(atajo) = ATAJO.get() else {
            return;
        };
        let tecla = atajo.detector.lock().ok().and_then(|d| {
            let teclas = match id {
                ID_DICTAR => d.dictar.teclas.clone(),
                ID_TRADUCIR => d.traducir.as_ref()?.teclas.clone(),
                _ => return None,
            };
            combinacion_reservable(&teclas).map(|(_, tecla)| tecla)
        });
        if let Some(tecla) = tecla {
            alimentar(atajo, tecla, true);
        }
    }

    fn alimentar(atajo: &Atajo, codigo: u32, abajo: bool) {
        let (eventos, alt) = atajo
            .detector
            .lock()
            .map(|mut d| {
                let eventos = d.tecla(codigo, abajo, Instant::now());
                let alt = abajo && eventos.iter().any(|(cual, _)| d.tiene_alt(*cual));
                (eventos, alt)
            })
            .unwrap_or_default();
        if alt {
            enmascarar_alt();
        }
        for (cual, evento) in eventos {
            (atajo.enviar)(cual, evento);
        }
    }

    /// Si se aprieta y se suelta `Alt` sin otra tecla en el medio, Windows activa la barra
    /// de menú de la app. Una tecla que no usa nadie (0xE8, sin asignar) en el medio lo
    /// evita, igual que hace AutoHotkey. Llega sin dispositivo, así que Wister la ignora.
    fn enmascarar_alt() {
        const VK_SIN_ASIGNAR: u16 = 0xE8;
        let evento = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_SIN_ASIGNAR,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let entradas = [evento(0), evento(KEYEVENTF_KEYUP)];
        unsafe {
            SendInput(2, entradas.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        }
    }

    /// Raw Input informa `VK_SHIFT`/`VK_CONTROL`/`VK_MENU` sin lado: se deduce del
    /// scan code y del prefijo E0. Devuelve `None` para las teclas "falsas" que genera
    /// el teclado (VKey 0xFF, o Shift con E0 alrededor de las flechas con Bloq Num).
    fn tecla_con_lado(vkey: u16, make_code: u16, flags: u16) -> Option<u32> {
        let e0 = flags as u32 & RI_KEY_E0 != 0;
        Some(match vkey {
            0xFF => return None,
            0x10 if e0 => return None,
            0x10 if make_code == 0x36 => 0xA1, // Shift derecho
            0x10 => 0xA0,                      // Shift izquierdo
            0x11 if e0 => 0xA3,                // Ctrl derecho
            0x11 => 0xA2,                      // Ctrl izquierdo
            0x12 if e0 => 0xA5,                // Alt derecho (AltGr)
            0x12 => 0xA4,                      // Alt izquierdo
            otra => otra as u32,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::tecla_con_lado;

        #[test]
        fn los_modificadores_se_separan_por_lado() {
            assert_eq!(tecla_con_lado(0x10, 0x2A, 0), Some(0xA0));
            assert_eq!(tecla_con_lado(0x10, 0x36, 0), Some(0xA1));
            assert_eq!(tecla_con_lado(0x11, 0x1D, 0), Some(0xA2));
            assert_eq!(tecla_con_lado(0x11, 0x1D, 2), Some(0xA3));
        }

        #[test]
        fn las_teclas_falsas_se_ignoran() {
            assert_eq!(tecla_con_lado(0xFF, 0, 0), None);
            // Shift "falso" con E0 que mandan algunas flechas con Bloq Num.
            assert_eq!(tecla_con_lado(0x10, 0x2A, 2), None);
        }

        #[test]
        fn las_demas_teclas_pasan_igual() {
            assert_eq!(tecla_con_lado(0x41, 0x1E, 0), Some(0x41));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atajos_validos_e_invalidos() {
        assert!(atajo_valido(&ATAJO_POR_DEFECTO));
        assert!(atajo_valido(&[0xA3])); // Ctrl derecho solo
        assert!(atajo_valido(&[0xA4, 0x78])); // Alt + F9
        assert!(!atajo_valido(&[]));
        assert!(!atajo_valido(&[0x41])); // una letra
        assert!(!atajo_valido(&[0xA2, 0x5B])); // Ctrl + Win
        assert!(!atajo_valido(&[0xA2, 0xA2])); // repetida
    }

    const ESPACIO: u32 = 0x20;
    const D: u32 = 0x44;

    #[test]
    fn una_tecla_comun_va_con_ctrl_o_alt() {
        assert!(atajo_valido(&[vk::LCONTROL, ESPACIO]));
        assert!(atajo_valido(&[0xA4, D])); // Alt + D
        assert!(atajo_valido(&[vk::LCONTROL, vk::LSHIFT, 0x31])); // Ctrl + Shift + 1
        assert!(!atajo_valido(&[ESPACIO])); // sola
        assert!(!atajo_valido(&[vk::LSHIFT, D])); // Shift + D escribiría una D
        assert!(!atajo_valido(&[vk::LCONTROL, D, ESPACIO])); // dos comunes
        assert!(!atajo_valido(&[0x78, D])); // F9 + D
    }

    #[test]
    fn ctrl_v_no_se_puede_usar_porque_wister_pega_con_el() {
        assert!(!atajo_valido(&[vk::LCONTROL, 0x56]));
        assert!(!atajo_valido(&[vk::LCONTROL, vk::LSHIFT, 0x56]));
        assert!(atajo_valido(&[0xA4, 0x56])); // Alt + V sí
    }

    #[test]
    fn solo_se_reservan_los_atajos_con_tecla_comun() {
        assert_eq!(combinacion_reservable(&ATAJO_POR_DEFECTO), None);
        assert_eq!(combinacion_reservable(&[0xA4, 0x78]), None); // Alt + F9
        assert_eq!(
            combinacion_reservable(&[vk::LCONTROL, ESPACIO]),
            Some((0x2, ESPACIO))
        );
        assert_eq!(
            combinacion_reservable(&[0xA3, 0xA5, vk::LSHIFT, D]),
            Some((0x2 | 0x1 | 0x4, D))
        );
    }

    #[test]
    fn ctrl_espacio_dicta_al_soltar() {
        let mut d = Detector::new(&[vk::LCONTROL, ESPACIO], false);
        let t0 = Instant::now();
        let en = |ms| t0 + Duration::from_millis(ms);
        assert_eq!(d.tecla(vk::LCONTROL, true, en(0)), None);
        assert_eq!(d.tecla(ESPACIO, true, en(10)), Some(Evento::Inicio));
        // La repetición del espacio no cuenta como otra tecla.
        assert_eq!(d.tecla(ESPACIO, true, en(600)), None);
        assert_eq!(
            d.tecla(ESPACIO, false, en(1010)),
            Some(Evento::Fin { ms: 1000 })
        );
    }

    const A: u32 = 0x41;

    struct Prueba {
        detector: Detector,
        t0: Instant,
    }

    impl Prueba {
        fn new() -> Self {
            Self {
                detector: Detector::new(&ATAJO_POR_DEFECTO, false),
                t0: Instant::now(),
            }
        }
        fn manos_libres() -> Self {
            Self {
                detector: Detector::new(&ATAJO_POR_DEFECTO, true),
                t0: Instant::now(),
            }
        }
        /// Toca el atajo: aprieta las dos teclas en `ms` y las suelta 100 ms después.
        fn tocar(&mut self, ms: u64) -> Vec<Evento> {
            [
                self.tecla(vk::LCONTROL, true, ms),
                self.tecla(vk::LSHIFT, true, ms),
                self.tecla(vk::LSHIFT, false, ms + 100),
                self.tecla(vk::LCONTROL, false, ms + 100),
            ]
            .into_iter()
            .flatten()
            .collect()
        }
        fn tecla(&mut self, codigo: u32, abajo: bool, ms: u64) -> Option<Evento> {
            let ahora = self.t0 + Duration::from_millis(ms);
            self.detector.tecla(codigo, abajo, ahora)
        }
    }

    #[test]
    fn apretar_y_soltar_el_atajo_dicta() {
        let mut p = Prueba::new();
        assert_eq!(p.tecla(vk::LCONTROL, true, 0), None);
        assert_eq!(p.tecla(vk::LSHIFT, true, 10), Some(Evento::Inicio));
        assert_eq!(
            p.tecla(vk::LSHIFT, false, 1510),
            Some(Evento::Fin { ms: 1500 })
        );
        assert_eq!(p.tecla(vk::LCONTROL, false, 1520), None);
    }

    #[test]
    fn el_orden_de_las_teclas_no_importa() {
        let mut p = Prueba::new();
        p.tecla(vk::LSHIFT, true, 0);
        assert_eq!(p.tecla(vk::LCONTROL, true, 5), Some(Evento::Inicio));
    }

    #[test]
    fn las_repeticiones_automaticas_se_ignoran() {
        let mut p = Prueba::new();
        p.tecla(vk::LCONTROL, true, 0);
        assert_eq!(p.tecla(vk::LSHIFT, true, 0), Some(Evento::Inicio));
        assert_eq!(p.tecla(vk::LSHIFT, true, 500), None);
        assert_eq!(p.tecla(vk::LCONTROL, true, 530), None);
        assert_eq!(
            p.tecla(vk::LCONTROL, false, 800),
            Some(Evento::Fin { ms: 800 })
        );
    }

    #[test]
    fn otra_tecla_cancela_y_no_vuelve_a_disparar_hasta_soltar() {
        let mut p = Prueba::new();
        p.tecla(vk::LCONTROL, true, 0);
        p.tecla(vk::LSHIFT, true, 0);
        assert_eq!(
            p.tecla(A, true, 400),
            Some(Evento::Cancelado {
                motivo: Motivo::OtraTecla
            })
        );
        assert_eq!(p.tecla(A, false, 450), None);
        assert_eq!(p.tecla(vk::LSHIFT, false, 900), None);
        // Con Ctrl todavía apretado, volver a apretar Shift arranca de nuevo.
        assert_eq!(p.tecla(vk::LSHIFT, true, 1000), Some(Evento::Inicio));
    }

    #[test]
    fn un_toque_corto_se_descarta() {
        let mut p = Prueba::new();
        p.tecla(vk::LCONTROL, true, 0);
        p.tecla(vk::LSHIFT, true, 0);
        assert_eq!(
            p.tecla(vk::LSHIFT, false, 120),
            Some(Evento::Cancelado {
                motivo: Motivo::ToqueCorto
            })
        );
    }

    #[test]
    fn las_teclas_derechas_no_disparan() {
        const RCONTROL: u32 = 0xA3;
        let mut p = Prueba::new();
        p.tecla(RCONTROL, true, 0);
        assert_eq!(p.tecla(vk::LSHIFT, true, 0), None);
    }

    #[test]
    fn con_manos_libres_un_toque_empieza_y_otro_termina() {
        let mut p = Prueba::manos_libres();
        assert_eq!(p.tocar(0), [Evento::Inicio, Evento::ManosLibres]);
        assert_eq!(p.tocar(5000), [Evento::Fin { ms: 5000 }]);
        // Después se puede volver a dictar de las dos formas.
        assert_eq!(p.tocar(6000), [Evento::Inicio, Evento::ManosLibres]);
    }

    #[test]
    fn con_manos_libres_mantener_apretado_sigue_andando() {
        let mut p = Prueba::manos_libres();
        p.tecla(vk::LCONTROL, true, 0);
        assert_eq!(p.tecla(vk::LSHIFT, true, 0), Some(Evento::Inicio));
        assert_eq!(
            p.tecla(vk::LSHIFT, false, 2000),
            Some(Evento::Fin { ms: 2000 })
        );
    }

    #[test]
    fn con_manos_libres_las_otras_teclas_no_cortan_y_esc_cancela() {
        let mut p = Prueba::manos_libres();
        p.tocar(0);
        assert_eq!(p.tecla(A, true, 500), None);
        assert_eq!(p.tecla(A, false, 550), None);
        // Ctrl solo (Ctrl+C, por ejemplo) tampoco termina.
        assert_eq!(p.tecla(vk::LCONTROL, true, 600), None);
        assert_eq!(p.tecla(vk::LCONTROL, false, 650), None);
        assert_eq!(
            p.tecla(vk::ESCAPE, true, 1000),
            Some(Evento::Cancelado {
                motivo: Motivo::OtraTecla
            })
        );
        p.tecla(vk::ESCAPE, false, 1050);
        assert_eq!(p.tocar(2000), [Evento::Inicio, Evento::ManosLibres]);
    }

    const LALT: u32 = 0xA4;

    fn atajos(traducir: &[u32]) -> (Atajos, Instant) {
        (
            Atajos::new(&ATAJO_POR_DEFECTO, traducir, false),
            Instant::now(),
        )
    }

    #[test]
    fn cada_atajo_dicta_en_su_modo() {
        let (mut a, t0) = atajos(&[vk::LCONTROL, LALT]);
        let en = |ms| t0 + Duration::from_millis(ms);
        assert!(a.tecla(vk::LCONTROL, true, en(0)).is_empty());
        assert_eq!(
            a.tecla(LALT, true, en(10)),
            [(Cual::Traducir, Evento::Inicio)]
        );
        assert_eq!(
            a.tecla(LALT, false, en(1010)),
            [(Cual::Traducir, Evento::Fin { ms: 1000 })]
        );
        // Con Ctrl todavía apretado, Shift dicta sin traducir.
        assert_eq!(
            a.tecla(vk::LSHIFT, true, en(1100)),
            [(Cual::Dictar, Evento::Inicio)]
        );
    }

    #[test]
    fn con_teclas_compartidas_gana_el_atajo_que_se_completa() {
        let (mut a, t0) = atajos(&[vk::LCONTROL, vk::LSHIFT, LALT]);
        let en = |ms| t0 + Duration::from_millis(ms);
        a.tecla(vk::LCONTROL, true, en(0));
        assert_eq!(
            a.tecla(vk::LSHIFT, true, en(10)),
            [(Cual::Dictar, Evento::Inicio)]
        );
        // El Alt es una tecla de más para el principal: se cancela y empieza el de traducir.
        assert_eq!(
            a.tecla(LALT, true, en(60)),
            [
                (
                    Cual::Dictar,
                    Evento::Cancelado {
                        motivo: Motivo::OtraTecla
                    }
                ),
                (Cual::Traducir, Evento::Inicio)
            ]
        );
        assert_eq!(
            a.tecla(LALT, false, en(2060)),
            [(Cual::Traducir, Evento::Fin { ms: 2000 })]
        );
    }

    #[test]
    fn sin_atajo_para_traducir_solo_dicta() {
        let (mut a, t0) = atajos(&[]);
        a.tecla(vk::LCONTROL, true, t0);
        assert!(a.tecla(LALT, true, t0).is_empty());
    }

    #[test]
    fn el_atajo_para_traducir_no_puede_ser_el_principal() {
        assert!(atajo_traducir_valido(&[], &ATAJO_POR_DEFECTO));
        assert!(atajo_traducir_valido(
            &[vk::LCONTROL, LALT],
            &ATAJO_POR_DEFECTO
        ));
        assert!(!atajo_traducir_valido(
            &[vk::LSHIFT, vk::LCONTROL],
            &ATAJO_POR_DEFECTO
        ));
        assert!(!atajo_traducir_valido(&[A], &ATAJO_POR_DEFECTO));
        assert!(atajo_traducir_valido(
            &[vk::LCONTROL, 0x20],
            &ATAJO_POR_DEFECTO
        ));
    }

    #[test]
    fn sin_manos_libres_esc_es_otra_tecla_cualquiera() {
        let mut p = Prueba::new();
        p.tocar(0);
        assert_eq!(p.tecla(vk::ESCAPE, true, 500), None);
    }
}
