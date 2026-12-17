//! Pegar el texto en la ventana activa: portapapeles + `Ctrl+V` (u otra combinación),
//! y después se restaura lo que había en el portapapeles.

// Fuera de Windows todavía no se pega (Fase 3).
#![cfg_attr(not(windows), allow(dead_code))]

use serde::Serialize;

use crate::config::MetodoPegado;

/// Cómo pegar: lo que dice la configuración.
#[derive(Debug, Clone, Copy, Default)]
pub struct Opciones {
    pub metodo: MetodoPegado,
    pub espacio_final: bool,
    pub enviar_enter: bool,
}

/// Cómo terminó el pegado. Salvo en `Hecho`, el texto queda en el portapapeles
/// para que el usuario lo pegue a mano.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "tipo", rename_all = "snake_case")]
pub enum Pegado {
    Hecho,
    /// Se dejó en el portapapeles a propósito ("Solo copiar" en la configuración).
    Copiado,
    /// La ventana activa corre como administrador y Windows (UIPI) no deja mandarle teclas.
    VentanaElevada,
    /// Seguían apretadas teclas modificadoras: un `Ctrl+V` podría haber sido `Ctrl+Shift+V`.
    TeclasApretadas,
    Error {
        mensaje: String,
    },
}

/// Hasta cuánto después de un dictado el siguiente se considera su continuación.
pub const CONTINUACION: std::time::Duration = std::time::Duration::from_secs(60);

/// Si el dictado continúa a otro (misma ventana, hace poco), se separa con un espacio:
/// si no, "Hola." + "Qué tal" quedaría "Hola.Qué tal". Con `espacio_final` el espacio
/// va siempre al final, y entonces el anterior ya lo dejó puesto.
pub fn separar(texto: &str, continua: bool, espacio_final: bool) -> String {
    let empieza_pegado = texto
        .chars()
        .next()
        .is_some_and(|c| c.is_whitespace() || ".,;:!?)]}…".contains(c));
    if espacio_final {
        format!("{texto} ")
    } else if continua && !empieza_pegado {
        format!(" {texto}")
    } else {
        texto.to_owned()
    }
}

#[cfg(windows)]
pub use windows::{titulo_ventana_activa, Pegador};

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::time::{Duration, Instant};

    use anyhow::{anyhow, bail, Context, Result};
    use windows_sys::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HWND};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
        GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL, VK_INSERT, VK_LWIN,
        VK_MENU, VK_RETURN, VK_RWIN, VK_SHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetForegroundWindow, GetWindowTextLengthW,
        GetWindowTextW, GetWindowThreadProcessId, PeekMessageW, TranslateMessage, HWND_MESSAGE,
        MSG, PM_REMOVE,
    };

    use super::{separar, MetodoPegado, Opciones, Pegado, CONTINUACION};

    /// Último pegado exitoso: a qué ventana y cuándo.
    type Ultimo = Option<(HWND, Instant)>;

    const CF_UNICODETEXT: u32 = 13;
    const VK_V: VIRTUAL_KEY = 0x56;
    /// Cuánto se espera antes de restaurar el portapapeles: la app destino lee el
    /// portapapeles cuando procesa el `Ctrl+V`, no cuando lo recibe.
    const ESPERA_RESTAURAR: Duration = Duration::from_millis(300);
    const ESPERA_TECLAS: Duration = Duration::from_millis(1500);
    /// Antes del `Enter`: algunas apps (las hechas con Electron, por ejemplo) insertan lo
    /// pegado un instante después, y el mensaje saldría vacío.
    const ESPERA_ENTER: Duration = Duration::from_millis(100);
    const BOMBEO: Duration = Duration::from_millis(10);

    struct Pedido {
        texto: String,
        /// `None`: solo dejarlo en el portapapeles, sin `Ctrl+V` ni restaurar lo anterior.
        pegar: Option<Opciones>,
        respuesta: Sender<Pegado>,
    }

    /// Maneja el portapapeles desde un hilo propio.
    ///
    /// El portapapeles necesita una ventana dueña, y Windows le manda mensajes
    /// sincrónicos (por ejemplo `WM_DESTROYCLIPBOARD` cuando otra app lo vacía): si el
    /// hilo dueño no los atiende, esa otra app se cuelga. Por eso el hilo bombea
    /// mensajes todo el tiempo, incluso mientras espera pedidos.
    pub struct Pegador {
        pedidos: Sender<Pedido>,
    }

    impl Pegador {
        pub fn iniciar() -> Result<Self> {
            let (tx, rx) = mpsc::channel();
            let (listo_tx, listo_rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("wister-portapapeles".into())
                .spawn(move || hilo(rx, listo_tx))
                .context("no se pudo crear el hilo del portapapeles")?;
            listo_rx
                .recv()
                .map_err(|_| anyhow!("el hilo del portapapeles terminó al iniciar"))??;
            Ok(Self { pedidos: tx })
        }

        pub fn pegar(&self, texto: &str, opciones: Opciones) -> Pegado {
            if opciones.metodo == MetodoPegado::SoloCopiar {
                return match self.pedir(texto, None) {
                    Pegado::Hecho => Pegado::Copiado,
                    otro => otro,
                };
            }
            self.pedir(texto, Some(opciones))
        }

        /// Deja el texto en el portapapeles para que el usuario lo pegue donde quiera.
        pub fn copiar(&self, texto: &str) -> Pegado {
            self.pedir(texto, None)
        }

        fn pedir(&self, texto: &str, pegar: Option<Opciones>) -> Pegado {
            let (tx, rx) = mpsc::channel();
            let pedido = Pedido {
                texto: texto.to_owned(),
                pegar,
                respuesta: tx,
            };
            if self.pedidos.send(pedido).is_err() {
                return error("el hilo del portapapeles no está corriendo");
            }
            rx.recv()
                .unwrap_or_else(|_| error("el hilo del portapapeles se cortó"))
        }
    }

    fn error(mensaje: &str) -> Pegado {
        Pegado::Error {
            mensaje: mensaje.to_owned(),
        }
    }

    fn hilo(pedidos: Receiver<Pedido>, listo: Sender<Result<()>>) {
        let ventana = unsafe { crear_ventana() };
        if ventana.is_null() {
            let _ = listo.send(Err(anyhow!("no se pudo crear la ventana del portapapeles")));
            return;
        }
        let _ = listo.send(Ok(()));
        let mut ultimo: Ultimo = None;
        loop {
            bombear();
            match pedidos.recv_timeout(BOMBEO) {
                Ok(pedido) => atender(ventana, pedido, &mut ultimo),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn atender(ventana: HWND, pedido: Pedido, ultimo: &mut Ultimo) {
        let responder = |p: Pegado| {
            let _ = pedido.respuesta.send(p);
        };
        let Some(opciones) = pedido.pegar else {
            return responder(dejar_en_portapapeles(ventana, &pedido.texto, Pegado::Hecho));
        };

        if !esperar_teclas_sueltas() {
            responder(dejar_en_portapapeles(
                ventana,
                &pedido.texto,
                Pegado::TeclasApretadas,
            ));
            return;
        }
        if ventana_activa_elevada() {
            responder(dejar_en_portapapeles(
                ventana,
                &pedido.texto,
                Pegado::VentanaElevada,
            ));
            return;
        }

        let destino = unsafe { GetForegroundWindow() };
        let continua = ultimo.is_some_and(|(v, t)| v == destino && t.elapsed() < CONTINUACION);
        let texto = separar(&pedido.texto, continua, opciones.espacio_final);

        let guardado = match guardar(ventana) {
            Ok(g) => g,
            Err(e) => return responder(error(&format!("{e:#}"))),
        };
        if let Err(e) = poner(ventana, &con_texto(&texto)) {
            return responder(error(&format!("{e:#}")));
        }
        let secuencia = unsafe { GetClipboardSequenceNumber() };
        if let Err(e) = enviar_pegar(opciones.metodo) {
            return responder(error(&format!("{e:#}")));
        }
        if opciones.enviar_enter {
            esperar_bombeando(ESPERA_ENTER);
            if let Err(e) = enviar_teclas(&[], VK_RETURN) {
                return responder(error(&format!("{e:#}")));
            }
        }
        responder(Pegado::Hecho);
        *ultimo = Some((destino, Instant::now()));

        esperar_bombeando(ESPERA_RESTAURAR);
        // Si mientras tanto alguien copió otra cosa, no se la pisa.
        if unsafe { GetClipboardSequenceNumber() } == secuencia {
            let mut guardado = guardado;
            guardado.extend(sin_historial());
            if let Err(e) = poner(ventana, &guardado) {
                log::warn!("no se pudo restaurar el portapapeles: {e:#}");
            }
        }
    }

    fn dejar_en_portapapeles(ventana: HWND, texto: &str, motivo: Pegado) -> Pegado {
        match poner(ventana, &con_texto(texto)) {
            Ok(()) => motivo,
            Err(e) => error(&format!("{e:#}")),
        }
    }

    type Entrada = (u32, Vec<u8>);

    /// El texto en UTF-16, marcado para que no entre al historial de `Win+V`.
    fn con_texto(texto: &str) -> Vec<Entrada> {
        let utf16: Vec<u8> = texto
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut entradas = vec![(CF_UNICODETEXT, utf16)];
        entradas.extend(sin_historial());
        entradas
    }

    /// Formatos que le piden a Windows no guardar el contenido en el historial ni en la nube.
    /// https://learn.microsoft.com/windows/win32/dataxchg/clipboard-formats#cloud-clipboard-and-clipboard-history-formats
    fn sin_historial() -> Vec<Entrada> {
        let formato = |nombre: &str| unsafe { RegisterClipboardFormatW(wide(nombre).as_ptr()) };
        vec![
            (
                formato("ExcludeClipboardContentFromMonitorProcessing"),
                vec![0; 4],
            ),
            (
                formato("CanIncludeInClipboardHistory"),
                0u32.to_le_bytes().to_vec(),
            ),
            (
                formato("CanUploadToCloudClipboard"),
                0u32.to_le_bytes().to_vec(),
            ),
        ]
    }

    /// Formatos cuyos datos no son memoria global (son objetos GDI o privados de la app):
    /// no se pueden copiar byte a byte. Windows sintetiza CF_BITMAP a partir de CF_DIB.
    fn es_copiable(formato: u32) -> bool {
        !matches!(
            formato,
            2 | 3 | 9 | 14 | 0x80 | 0x82 | 0x83 | 0x8E | 0x200..=0x3FF
        )
    }

    fn guardar(ventana: HWND) -> Result<Vec<Entrada>> {
        let _abierto = Abierto::abrir(ventana)?;
        let mut entradas = Vec::new();
        let mut formato = 0;
        loop {
            formato = unsafe { EnumClipboardFormats(formato) };
            if formato == 0 {
                break;
            }
            if !es_copiable(formato) {
                continue;
            }
            unsafe {
                let datos = GetClipboardData(formato);
                if datos.is_null() {
                    continue;
                }
                let tam = GlobalSize(datos);
                let puntero = GlobalLock(datos) as *const u8;
                if puntero.is_null() {
                    continue;
                }
                entradas.push((formato, std::slice::from_raw_parts(puntero, tam).to_vec()));
                GlobalUnlock(datos);
            }
        }
        Ok(entradas)
    }

    fn poner(ventana: HWND, entradas: &[Entrada]) -> Result<()> {
        let _abierto = Abierto::abrir(ventana)?;
        unsafe {
            if EmptyClipboard() == 0 {
                bail!("no se pudo vaciar el portapapeles");
            }
            for (formato, bytes) in entradas {
                let memoria = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
                if memoria.is_null() {
                    bail!("no hay memoria para el portapapeles");
                }
                let destino = GlobalLock(memoria) as *mut u8;
                if destino.is_null() {
                    GlobalFree(memoria);
                    continue;
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), destino, bytes.len());
                GlobalUnlock(memoria);
                // Si SetClipboardData funciona, la memoria pasa a ser del sistema.
                if SetClipboardData(*formato, memoria as HANDLE).is_null() {
                    GlobalFree(memoria);
                }
            }
        }
        Ok(())
    }

    /// Portapapeles abierto; se cierra al salir del alcance.
    struct Abierto;

    impl Abierto {
        fn abrir(ventana: HWND) -> Result<Self> {
            // Otra app puede tenerlo abierto un instante: se reintenta un rato.
            for _ in 0..30 {
                if unsafe { OpenClipboard(ventana) } != 0 {
                    return Ok(Abierto);
                }
                esperar_bombeando(BOMBEO);
            }
            bail!("otra aplicación tiene el portapapeles abierto")
        }
    }

    impl Drop for Abierto {
        fn drop(&mut self) {
            unsafe { CloseClipboard() };
        }
    }

    fn enviar_pegar(metodo: MetodoPegado) -> Result<()> {
        match metodo {
            MetodoPegado::ShiftInsert => enviar_teclas(&[VK_SHIFT], VK_INSERT),
            MetodoPegado::CtrlShiftV => enviar_teclas(&[VK_CONTROL, VK_SHIFT], VK_V),
            MetodoPegado::CtrlV | MetodoPegado::SoloCopiar => enviar_teclas(&[VK_CONTROL], VK_V),
        }
    }

    /// Aprieta los modificadores, la tecla, y los suelta en orden inverso.
    fn enviar_teclas(modificadores: &[VIRTUAL_KEY], tecla: VIRTUAL_KEY) -> Result<()> {
        let evento = |vk: VIRTUAL_KEY, soltar: bool| {
            let mut flags = if soltar { KEYEVENTF_KEYUP } else { 0 };
            // Insert de las flechas, no el 0 del teclado numérico.
            if vk == VK_INSERT {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            }
        };
        let entradas: Vec<INPUT> = modificadores
            .iter()
            .map(|&m| evento(m, false))
            .chain([evento(tecla, false), evento(tecla, true)])
            .chain(modificadores.iter().rev().map(|&m| evento(m, true)))
            .collect();
        let enviadas = unsafe {
            SendInput(
                entradas.len() as u32,
                entradas.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if enviadas as usize != entradas.len() {
            bail!("Windows no aceptó las teclas para pegar");
        }
        Ok(())
    }

    /// Espera a que no quede ningún modificador apretado. Devuelve `false` si no se soltaron a tiempo.
    fn esperar_teclas_sueltas() -> bool {
        let limite = Instant::now() + ESPERA_TECLAS;
        loop {
            let apretada = [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
                .iter()
                .any(|&vk| unsafe { GetAsyncKeyState(vk as i32) } < 0);
            if !apretada {
                return true;
            }
            if Instant::now() >= limite {
                return false;
            }
            esperar_bombeando(BOMBEO);
        }
    }

    /// Título de la ventana activa (para el historial), o `None` si no tiene.
    pub fn titulo_ventana_activa() -> Option<String> {
        unsafe {
            let ventana = GetForegroundWindow();
            if ventana.is_null() {
                return None;
            }
            let largo = GetWindowTextLengthW(ventana);
            if largo <= 0 {
                return None;
            }
            let mut buffer = vec![0u16; largo as usize + 1];
            let copiados = GetWindowTextW(ventana, buffer.as_mut_ptr(), buffer.len() as i32);
            let titulo = String::from_utf16_lossy(&buffer[..copiados.max(0) as usize]);
            let titulo = titulo.trim();
            (!titulo.is_empty()).then(|| titulo.to_owned())
        }
    }

    /// Si la ventana activa corre elevada y Wister no: UIPI bloquearía el `Ctrl+V`
    /// sin avisar (SendInput no informa ese caso).
    fn ventana_activa_elevada() -> bool {
        unsafe {
            let ventana = GetForegroundWindow();
            if ventana.is_null() {
                return false;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(ventana, &mut pid);
            if token_elevado(GetCurrentProcess()) == Some(true) {
                return false;
            }
            let proceso = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if proceso.is_null() {
                return false;
            }
            // Sin permiso para leer el token de un proceso casi siempre es porque está elevado.
            let elevado = token_elevado(proceso).unwrap_or(true);
            CloseHandle(proceso);
            elevado
        }
    }

    unsafe fn token_elevado(proceso: HANDLE) -> Option<bool> {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(proceso, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut elevacion = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut largo = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevacion as *mut _ as *mut c_void,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut largo,
        );
        CloseHandle(token);
        (ok != 0).then_some(elevacion.TokenIsElevated != 0)
    }

    unsafe fn crear_ventana() -> HWND {
        // Ventana "solo mensajes": invisible, no aparece en la barra de tareas.
        CreateWindowExW(
            0,
            wide("STATIC").as_ptr(),
            wide("Wister portapapeles").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        )
    }

    fn bombear() {
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn esperar_bombeando(duracion: Duration) {
        let limite = Instant::now() + duracion;
        while Instant::now() < limite {
            bombear();
            std::thread::sleep(BOMBEO);
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_dictado_que_continua_a_otro_lleva_espacio() {
        assert_eq!(separar("Qué tal", true, false), " Qué tal");
    }

    #[test]
    fn el_primer_dictado_no_lleva_espacio() {
        assert_eq!(separar("Hola.", false, false), "Hola.");
    }

    #[test]
    fn la_puntuacion_inicial_no_se_separa() {
        assert_eq!(separar(", y además", true, false), ", y además");
        assert_eq!(separar("?", true, false), "?");
        assert_eq!(separar(" ya separado", true, false), " ya separado");
    }

    #[test]
    fn con_espacio_final_el_espacio_va_solo_al_final() {
        assert_eq!(separar("Hola.", false, true), "Hola. ");
        // El dictado anterior ya dejó su espacio: no se agrega otro adelante.
        assert_eq!(separar("Qué tal", true, true), "Qué tal ");
    }
}
