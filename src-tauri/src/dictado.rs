//! Hilo de dictado: carga el modelo, graba mientras el atajo está apretado y
//! transcribe al soltarlo. También atiende los cambios de configuración.
//!
//! Todo pasa en un solo hilo, así que la grabación (`cpal::Stream`) nunca cambia de hilo.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use wister_core::audio::{self, Audio, Recording};
use wister_core::vad::Vad;
use wister_core::{models, stt};

use crate::config::{Config, ConfigActual};
use crate::diccionario;
use crate::historial;
use crate::hotkey::{Cual, Evento, Motivo, DURACION_MINIMA};
use crate::overlay;
use crate::pegar::Pegado;
use crate::rendimiento;
use crate::sistema::Sistema;
use crate::sonidos::{self, Sonido};

/// Lo que le llega al hilo de dictado.
#[derive(Debug)]
pub enum Mensaje {
    // Fuera de Windows todavía no hay atajo global.
    #[cfg_attr(not(windows), allow(dead_code))]
    Atajo(Cual, Evento),
    Config(Config),
    /// Terminó una descarga: si no había modelo cargado, se reintenta.
    ModeloDescargado,
    /// Abrir un micrófono solo para mostrar su nivel en la configuración.
    ProbarMicrofono(Option<String>),
    DetenerPrueba,
    /// Prueba de rendimiento: grabar la frase (con el micrófono de la configuración)...
    GrabarRendimiento {
        frase: &'static str,
        idioma: &'static str,
    },
    /// ...y medir cada modelo con lo grabado.
    MedirRendimiento,
    CancelarRendimiento,
    /// Copiar el último dictado al portapapeles, desde la bandeja.
    CopiarUltimo,
}

/// El texto del último dictado de esta sesión, para copiarlo desde la bandeja.
#[derive(Default)]
pub struct UltimoDictado(pub Mutex<Option<String>>);

/// Para mandarle mensajes al hilo de dictado desde los comandos de la UI.
pub struct CanalDictado(pub Sender<Mensaje>);

/// Estado de la app, que la UI pide al abrirse y después sigue por el evento `estado`.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(tag = "tipo", rename_all = "snake_case")]
pub enum Estado {
    #[default]
    Iniciando,
    CargandoModelo {
        modelo: String,
    },
    Listo {
        modelo: String,
        gpu: bool,
    },
    Grabando {
        /// Con el atajo de traducir: el texto sale en inglés.
        traducir: bool,
    },
    Transcribiendo,
    Error {
        mensaje: String,
    },
}

/// Resultado de cada dictado, que se manda por el evento `resultado`.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "tipo", rename_all = "snake_case")]
pub enum Resultado {
    Texto {
        texto: String,
        audio_ms: u64,
        /// Desde que se soltó el atajo hasta tener el texto.
        espera_ms: u64,
        /// Lo que tardó en abrirse el micrófono al apretar el atajo.
        microfono_ms: u64,
        pegado: Pegado,
        /// Título de la ventana activa al soltar el atajo.
        app: Option<String>,
    },
    Descartado {
        motivo: Descarte,
    },
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Descarte {
    OtraTecla,
    ToqueCorto,
    /// Sin voz según el filtro de energía o el VAD, o una frase que Whisper inventó.
    SinVoz,
}

#[derive(Default)]
pub struct EstadoActual(pub Mutex<Estado>);

#[tauri::command]
pub fn estado_actual(estado: tauri::State<EstadoActual>) -> Estado {
    estado.0.lock().map(|e| e.clone()).unwrap_or_default()
}

/// Modelo por defecto según los resultados de la Fase 0 (ver docs/fase-0.md).
pub fn modelo_por_defecto(usar_gpu: bool) -> &'static str {
    elegir_por_defecto(usa_gpu(usar_gpu), crate::sistema::ram_mb())
}

/// Si Whisper va a usar la GPU con `usar_gpu` de la configuración.
pub fn usa_gpu(usar_gpu: bool) -> bool {
    usar_gpu && stt::gpu_available()
}

/// `turbo-q5_0` con GPU y `small` sin GPU; si no entra en la RAM, el mejor que entre.
fn elegir_por_defecto(gpu: bool, ram_mb: u64) -> &'static str {
    let preferido = if gpu { "large-v3-turbo-q5_0" } else { "small" };
    let catalogo = models::CATALOG;
    let hasta = catalogo
        .iter()
        .position(|m| m.name == preferido)
        .unwrap_or(0);
    catalogo[..=hasta]
        .iter()
        .rev()
        .find(|m| m.fits_in_ram(ram_mb))
        .unwrap_or(&catalogo[0])
        .name
}

pub fn iniciar(app: AppHandle, mensajes: Receiver<Mensaje>, config: Config) -> Result<()> {
    std::thread::Builder::new()
        .name("wister-dictado".into())
        .spawn(move || {
            stt::silence_native_logs();
            // Acá y no en el `setup`: listar las GPU inicializa Vulkan, y eso tarda.
            log::info!("{}", Sistema::detectar().resumen());
            let mut dictado = match Dictado::new(&app, config) {
                Ok(d) => d,
                Err(e) => return publicar_error(&app, &e),
            };
            dictado.cargar_modelo();
            // Lo que se apretó mientras cargaba el modelo ya no tiene sentido.
            let pendientes: Vec<_> = mensajes.try_iter().collect();
            for m in pendientes {
                if !matches!(m, Mensaje::Atajo(..)) {
                    dictado.recibir(m);
                }
            }
            loop {
                // Mientras hay una grabación sin confirmar, se espera con plazo: si vence
                // sin que se suelte el atajo ni se toque otra tecla, se confirma. Si no, el
                // plazo es el de liberar el modelo, si está activado.
                let plazo = dictado.confirmar_en.or_else(|| dictado.liberar_en());
                let mensaje = match plazo {
                    Some(plazo) => {
                        match mensajes.recv_timeout(plazo.saturating_duration_since(Instant::now()))
                        {
                            Ok(m) => m,
                            Err(RecvTimeoutError::Timeout) => {
                                if dictado.confirmar_en.is_some() {
                                    dictado.confirmar();
                                } else {
                                    dictado.liberar_modelo();
                                }
                                continue;
                            }
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    None => match mensajes.recv() {
                        Ok(m) => m,
                        Err(_) => return,
                    },
                };
                dictado.recibir(mensaje);
            }
        })
        .context("no se pudo crear el hilo de dictado")?;
    Ok(())
}

struct Grabacion {
    recording: Recording,
    microfono_ms: u64,
    /// Si ya se mostró (overlay, sonido). Ver `Dictado::confirmar`.
    confirmada: bool,
    /// Qué atajo la empezó: los eventos del otro no la tocan.
    cual: Cual,
}

struct GrabacionRendimiento {
    recording: Recording,
    frase: &'static str,
    idioma: &'static str,
}

struct Modelo {
    nombre: String,
    engine: stt::Engine,
    /// Lo que tardó el calentamiento: dice si despertar la GPU es barato.
    calentamiento: Duration,
}

struct Dictado {
    app: AppHandle,
    config: Config,
    /// Silero VAD; si no se pudo cargar, queda solo el filtro por energía.
    vad: Option<Vad>,
    modelo: Option<Modelo>,
    /// Modelo aparte para el atajo de traducir (`modelo_traducir`). Se carga la primera
    /// vez que se usa ese atajo y queda cargado.
    traductor: Option<Modelo>,
    /// Estado al que se vuelve después de cada dictado (`Listo`, o el error de carga).
    reposo: Estado,
    grabacion: Option<Grabacion>,
    /// Cuándo confirmar la grabación en curso.
    confirmar_en: Option<Instant>,
    /// Micrófono abierto para el medidor de nivel de la configuración.
    prueba: Option<Recording>,
    /// Frase que se está grabando para la prueba de rendimiento.
    rendimiento: Option<GrabacionRendimiento>,
    /// Último micrófono anotado en el registro, para anotarlo solo cuando cambia.
    ultimo_microfono: String,
    /// Cuándo se usó Whisper por última vez (ver `despertar_gpu`).
    ultimo_uso: Option<Instant>,
    /// Se sacó el modelo de la memoria por no usarlo: se vuelve a cargar al dictar.
    liberado: bool,
    #[cfg(windows)]
    pegador: crate::pegar::Pegador,
}

impl Dictado {
    fn new(app: &AppHandle, config: Config) -> Result<Self> {
        let vad = Vad::load()
            .map_err(|e| log::warn!("sin VAD, solo el filtro por energía: {e:#}"))
            .ok();
        Ok(Self {
            app: app.clone(),
            config,
            vad,
            modelo: None,
            traductor: None,
            reposo: Estado::Iniciando,
            grabacion: None,
            confirmar_en: None,
            prueba: None,
            rendimiento: None,
            ultimo_microfono: String::new(),
            ultimo_uso: None,
            liberado: false,
            #[cfg(windows)]
            pegador: crate::pegar::Pegador::iniciar()?,
        })
    }

    fn recibir(&mut self, mensaje: Mensaje) {
        match mensaje {
            Mensaje::Atajo(cual, evento) => self.atender(cual, evento),
            Mensaje::Config(config) => {
                // El idioma, el micrófono y el vocabulario se leen en cada dictado; el
                // modelo solo se recarga si cambió, y si estaba liberado, al dictar.
                self.config = config;
                if !self.liberado {
                    self.cargar_modelo();
                }
                // Si cambió el modelo para traducir, se suelta el anterior; el nuevo se
                // carga al usarlo.
                if self
                    .traductor
                    .as_ref()
                    .is_some_and(|t| Some(&t.nombre) != self.nombre_traductor().as_ref())
                {
                    self.traductor = None;
                }
            }
            Mensaje::ModeloDescargado => {
                if self.modelo.is_none() && !self.liberado {
                    self.cargar_modelo();
                }
            }
            Mensaje::ProbarMicrofono(nombre) => {
                // Cambio de micrófono con el medidor andando: sin avisar, porque sigue.
                if let Some(r) = self.prueba.take() {
                    r.stop();
                }
                let app = self.app.clone();
                let nivel = move |rms: f32| {
                    let _ = app.emit_to("config", "nivel_prueba", rms);
                };
                match audio::start_recording_with_levels(nombre.as_deref(), nivel) {
                    Ok(r) => self.prueba = Some(r),
                    Err(e) => publicar_error(&self.app, &e),
                }
            }
            Mensaje::DetenerPrueba => self.detener_prueba(),
            Mensaje::GrabarRendimiento { frase, idioma } => {
                self.cancelar_rendimiento();
                if self.grabacion.is_some() {
                    return;
                }
                self.detener_prueba();
                match self.abrir_microfono("config", "nivel_prueba") {
                    Ok(recording) => {
                        self.rendimiento = Some(GrabacionRendimiento {
                            recording,
                            frase,
                            idioma,
                        })
                    }
                    Err(e) => emitir_rendimiento(
                        &self.app,
                        rendimiento::Evento::Error {
                            mensaje: format!("{e:#}"),
                        },
                    ),
                }
            }
            Mensaje::MedirRendimiento => self.medir_rendimiento(),
            Mensaje::CancelarRendimiento => self.cancelar_rendimiento(),
            Mensaje::CopiarUltimo => self.copiar_ultimo(),
        }
    }

    /// Pegar desde la bandeja no es confiable: al abrir el menú el foco pasa a la barra
    /// de tareas y Windows no deja devolvérselo a otra app. Se copia y se avisa.
    fn copiar_ultimo(&mut self) {
        let texto = self
            .app
            .try_state::<UltimoDictado>()
            .and_then(|u| u.0.lock().ok().and_then(|t| t.clone()));
        let Some(texto) = texto else {
            return;
        };
        match self.copiar(&texto) {
            Pegado::Hecho | Pegado::Copiado => {
                overlay::avisar(&self.app, "Copiado al portapapeles")
            }
            otro => log::warn!("no se pudo copiar el último dictado: {otro:?}"),
        }
    }

    fn cancelar_rendimiento(&mut self) {
        if let Some(r) = self.rendimiento.take() {
            r.recording.stop();
        }
    }

    fn medir_rendimiento(&mut self) {
        let Some(grabacion) = self.rendimiento.take() else {
            return;
        };
        let audio = grabacion.recording.stop();
        let voz = match preparar_rendimiento(audio, self.vad.as_mut()) {
            Ok(v) => v,
            Err(e) => {
                return emitir_rendimiento(
                    &self.app,
                    rendimiento::Evento::Error {
                        mensaje: format!("{e:#}"),
                    },
                )
            }
        };
        log::info!(
            "prueba de rendimiento con {:.1} s de voz",
            voz.duration_secs()
        );
        // Mientras se mide no se dicta: cada modelo se carga y se libera, y el de la
        // configuración se libera antes para no ocupar memoria de más.
        #[cfg(windows)]
        crate::hotkey::pausar(true);
        self.modelo = None;
        self.traductor = None;
        let app = self.app.clone();
        let mediciones = rendimiento::medir(&voz, grabacion.frase, grabacion.idioma, |e| {
            emitir_rendimiento(&app, e)
        });
        emitir_rendimiento(
            &self.app,
            rendimiento::Evento::Fin {
                voz_ms: (voz.duration_secs() * 1000.0) as u64,
                recomendado: rendimiento::recomendar(&mediciones, usa_gpu(self.config.usar_gpu)),
            },
        );
        self.cargar_modelo();
        #[cfg(windows)]
        crate::hotkey::pausar(false);
    }

    fn detener_prueba(&mut self) {
        // `stop` además termina el hilo que junta las muestras: no alcanza con soltarla.
        if let Some(r) = self.prueba.take() {
            r.stop();
            let _ = self.app.emit_to("config", "prueba_detenida", ());
        }
    }

    fn nombre_modelo(&self) -> String {
        self.config
            .modelo
            .clone()
            .unwrap_or_else(|| modelo_por_defecto(self.config.usar_gpu).to_owned())
    }

    /// El modelo aparte para traducir, si hay uno distinto del de dictar.
    fn nombre_traductor(&self) -> Option<String> {
        self.config
            .modelo_traducir
            .clone()
            .filter(|t| *t != self.nombre_modelo())
    }

    /// Carga el modelo para traducir si hace falta y no está. Si falla, se traduce con
    /// el de dictar.
    fn cargar_traductor(&mut self) {
        let Some(nombre) = self.nombre_traductor() else {
            self.traductor = None;
            return;
        };
        let gpu = usa_gpu(self.config.usar_gpu);
        if self
            .traductor
            .as_ref()
            .is_some_and(|t| t.nombre == nombre && t.engine.gpu == gpu)
        {
            return;
        }
        self.traductor = None;
        match cargar_engine(&nombre, &self.opciones(), gpu) {
            Ok((engine, calentamiento)) => {
                self.traductor = Some(Modelo {
                    nombre,
                    engine,
                    calentamiento,
                });
                self.ultimo_uso = Some(Instant::now());
            }
            Err(e) => log::error!("no se pudo cargar el modelo para traducir: {e:#}"),
        }
    }

    /// El modelo con el que se transcribe lo grabado con `cual`.
    fn modelo_para(&mut self, cual: Cual) -> Option<&mut Modelo> {
        match cual {
            Cual::Traducir if self.traductor.is_some() => self.traductor.as_mut(),
            _ => self.modelo.as_mut(),
        }
    }

    fn opciones(&self) -> stt::Options {
        stt::Options {
            language: self.config.idioma.clone(),
            initial_prompt: diccionario::pista(&self.config.vocabulario),
            ..Default::default()
        }
    }

    /// Cuándo liberar el modelo, si está activado y no se está usando.
    fn liberar_en(&self) -> Option<Instant> {
        let minutos = self.config.liberar_modelo_min;
        if minutos == 0
            || (self.modelo.is_none() && self.traductor.is_none())
            || self.grabacion.is_some()
            || self.rendimiento.is_some()
        {
            return None;
        }
        Some(self.ultimo_uso? + Duration::from_secs(u64::from(minutos) * 60))
    }

    fn liberar_modelo(&mut self) {
        for m in [self.modelo.take(), self.traductor.take()]
            .into_iter()
            .flatten()
        {
            log::info!(
                "modelo {} liberado tras {} min sin dictar",
                m.nombre,
                self.config.liberar_modelo_min
            );
            self.liberado = true;
        }
    }

    /// Carga el modelo de la configuración, salvo que ya esté cargado así.
    fn cargar_modelo(&mut self) {
        self.liberado = false;
        let nombre = self.nombre_modelo();
        let gpu = usa_gpu(self.config.usar_gpu);
        if self
            .modelo
            .as_ref()
            .is_some_and(|m| m.nombre == nombre && m.engine.gpu == gpu)
        {
            return;
        }
        // Se libera el anterior antes de cargar: si no, por un momento ocupan memoria los dos.
        self.modelo = None;
        publicar(
            &self.app,
            Estado::CargandoModelo {
                modelo: nombre.clone(),
            },
        );
        let resultado = cargar_engine(&nombre, &self.opciones(), gpu);
        // La marca de `gpu::preparar` cubre el arranque de Vulkan y la primera carga.
        crate::gpu::desmarcar();
        match resultado {
            Ok((engine, calentamiento)) => {
                self.reposo = Estado::Listo {
                    modelo: nombre.clone(),
                    gpu: engine.gpu,
                };
                self.modelo = Some(Modelo {
                    nombre,
                    engine,
                    calentamiento,
                });
                // Cuenta como uso: el plazo para liberarlo corre desde ahora.
                self.ultimo_uso = Some(Instant::now());
            }
            Err(e) => {
                log::error!("{e:#}");
                self.reposo = Estado::Error {
                    mensaje: format!("{e:#}"),
                };
            }
        }
        publicar(&self.app, self.reposo.clone());
    }

    fn atender(&mut self, cual: Cual, evento: Evento) {
        // Mientras se graba con un atajo, lo que haga el otro no cuenta.
        if self.grabacion.as_ref().is_some_and(|g| g.cual != cual) {
            return;
        }
        if !matches!(evento, Evento::Inicio) {
            self.confirmar_en = None;
        }
        let resultado = match evento {
            Evento::Inicio => {
                self.grabar(cual);
                return;
            }
            // Fue un toque y no un atajo común: se muestra ya, sin esperar el plazo.
            Evento::ManosLibres => {
                if self.grabacion.as_ref().is_some_and(|g| !g.confirmada) {
                    self.confirmar();
                }
                return;
            }
            Evento::Cancelado { motivo } => {
                // Se descarta lo grabado sin transcribir. Si ni se había confirmado, fue
                // un atajo común o un toque: no vale la pena anotarlo en el historial.
                let confirmada = self.grabacion.take().is_some_and(|g| {
                    g.recording.stop();
                    g.confirmada
                });
                Ok(confirmada.then_some(Resultado::Descartado {
                    motivo: match motivo {
                        Motivo::OtraTecla => Descarte::OtraTecla,
                        Motivo::ToqueCorto => Descarte::ToqueCorto,
                    },
                }))
            }
            Evento::Fin { .. } => self.transcribir(),
        };
        match resultado {
            Ok(Some(r)) => {
                anotar(&r);
                let _ = self.app.emit("resultado", &r);
                publicar(&self.app, self.reposo.clone());
                if let Resultado::Texto {
                    pegado: Pegado::Copiado,
                    ..
                } = &r
                {
                    if self.config.mostrar_overlay {
                        overlay::avisar(&self.app, "Copiado al portapapeles");
                    }
                }
                // Después de ocultar el overlay: guardar puede tardar (la primera vez abre la base).
                if let Resultado::Texto {
                    texto,
                    audio_ms,
                    app,
                    ..
                } = &r
                {
                    if let Some(u) = self.app.try_state::<UltimoDictado>() {
                        if let Ok(mut u) = u.0.lock() {
                            *u = Some(texto.clone());
                        }
                    }
                    if self.config.guardar_historial {
                        historial::anotar(&self.app, texto, *audio_ms, app.as_deref());
                    }
                }
            }
            Ok(None) => publicar(&self.app, self.reposo.clone()),
            Err(e) => publicar_error(&self.app, &e),
        }
    }

    fn grabar(&mut self, cual: Cual) {
        if self.grabacion.is_some() {
            return;
        }
        // El dictado tiene prioridad sobre el medidor y la prueba de la configuración.
        self.detener_prueba();
        if self.rendimiento.is_some() {
            self.cancelar_rendimiento();
            emitir_rendimiento(
                &self.app,
                rendimiento::Evento::Error {
                    mensaje: "Se canceló la prueba porque empezaste a dictar.".into(),
                },
            );
        }
        let inicio = Instant::now();
        let recording = match self.abrir_microfono("overlay", "nivel") {
            Ok(r) => r,
            Err(e) => return publicar_error(&self.app, &e),
        };
        self.grabacion = Some(Grabacion {
            recording,
            microfono_ms: inicio.elapsed().as_millis() as u64,
            confirmada: false,
            cual,
        });
        // Se graba desde ya para no perder el principio, pero el overlay y el sonido
        // esperan: si en ese lapso se toca otra tecla es un atajo común (Ctrl+Shift+T)
        // y no tiene que aparecer nada.
        self.confirmar_en = Some(inicio + DURACION_MINIMA);
    }

    fn confirmar(&mut self) {
        self.confirmar_en = None;
        let Some(g) = self.grabacion.as_mut() else {
            return;
        };
        g.confirmada = true;
        let traducir = g.cual == Cual::Traducir;
        // Se graba igual mientras se carga: el micrófono junta audio en su propio hilo.
        if self.liberado {
            self.cargar_modelo();
        }
        publicar(&self.app, Estado::Grabando { traducir });
        if self.config.sonidos {
            sonidos::reproducir(Sonido::Inicio);
        }
        // Con la onda ya a la vista: el nivel del micrófono no pasa por este hilo, así
        // que sigue moviéndose mientras se carga.
        if traducir {
            self.cargar_traductor();
        }
        self.despertar_gpu(if traducir {
            Cual::Traducir
        } else {
            Cual::Dictar
        });
    }

    /// Si la GPU estuvo quieta, le da un trabajo corto mientras el usuario habla, para
    /// que suba los relojes antes de transcribir: después de 30 s quieta, una RTX 5070 Ti
    /// tardaba 2 a 3 veces más (60 → 180–270 ms), y despertándola, lo mismo que en uso.
    /// Se hace acá y no al apretar el atajo: a los 300 ms ya se sabe que no es un atajo
    /// común. Solo si es barato: en una GPU lenta el trabajo mismo demoraría el dictado.
    fn despertar_gpu(&mut self, cual: Cual) {
        const QUIETA: Duration = Duration::from_secs(5);
        const BARATO: Duration = Duration::from_millis(300);
        if self.ultimo_uso.is_some_and(|u| u.elapsed() < QUIETA) {
            return;
        }
        let opciones = stt::Options {
            initial_prompt: None,
            ..self.opciones()
        };
        let Some(modelo) = self
            .modelo_para(cual)
            .filter(|m| m.engine.gpu && m.calentamiento < BARATO)
        else {
            return;
        };
        match modelo.engine.transcribe(&silencio(), &opciones) {
            Ok(t) => log::info!("GPU despertada en {} ms", t.elapsed.as_millis()),
            Err(e) => log::warn!("no se pudo despertar la GPU: {e:#}"),
        }
        self.ultimo_uso = Some(Instant::now());
    }

    /// Abre el micrófono de la configuración y manda el nivel a `ventana` por `evento`.
    fn abrir_microfono(
        &mut self,
        ventana: &'static str,
        evento: &'static str,
    ) -> Result<Recording> {
        let nivel = |app: AppHandle| {
            move |rms: f32| {
                let _ = app.emit_to(ventana, evento, rms);
            }
        };
        let elegido = self.config.microfono.as_deref();
        let recording = match audio::start_recording_with_levels(elegido, nivel(self.app.clone())) {
            // Si el micrófono elegido no está (se desconectó el USB, por ejemplo), se usa
            // el predeterminado antes que no dictar.
            Err(e) if elegido.is_some() => {
                log::warn!("{e:#}; se usa el micrófono predeterminado");
                audio::start_recording_with_levels(None, nivel(self.app.clone()))
            }
            r => r,
        }?;
        if recording.device_name != self.ultimo_microfono {
            log::info!("micrófono: {}", recording.device_name);
            self.ultimo_microfono = recording.device_name.clone();
        }
        Ok(recording)
    }

    fn transcribir(&mut self) -> Result<Option<Resultado>> {
        let Some(grabacion) = self.grabacion.take() else {
            return Ok(None);
        };
        let audio = grabacion.recording.stop();
        if grabacion.confirmada && self.config.sonidos {
            sonidos::reproducir(Sonido::Fin);
        }
        let soltado = Instant::now();
        // Se toma ahora: mientras Whisper transcribe el usuario puede cambiar de ventana.
        let app = ventana_activa();
        if !audio.has_voice() {
            return Ok(Some(Resultado::Descartado {
                motivo: Descarte::SinVoz,
            }));
        }
        let opciones = stt::Options {
            translate: grabacion.cual == Cual::Traducir,
            ..self.opciones()
        };
        let modelo = match grabacion.cual {
            Cual::Traducir if self.traductor.is_some() => self.traductor.as_mut(),
            _ => self.modelo.as_mut(),
        };
        let Some(modelo) = modelo else {
            bail!("no hay un modelo cargado: elegí o descargá uno en Configuración");
        };
        publicar(&self.app, Estado::Transcribiendo);
        let audio_ms = (audio.duration_secs() * 1000.0) as u64;
        let mut a16k = audio.to_whisper()?;
        if let Some(vad) = self.vad.as_mut() {
            let voz = vad.speech(&a16k)?;
            if voz.samples.is_empty() {
                return Ok(Some(Resultado::Descartado {
                    motivo: Descarte::SinVoz,
                }));
            }
            a16k = voz;
        }
        let remuestreo = soltado.elapsed();
        let quieta = self.ultimo_uso.map(|u| u.elapsed().as_secs());
        let transcript = modelo.engine.transcribe(&a16k, &opciones)?;
        self.ultimo_uso = Some(Instant::now());
        // Cuánto estuvo quieta antes: sirve para ver si la GPU tarda más después de un rato.
        log::info!(
            "remuestreo y VAD {} ms + whisper {} ms ({:.1} s de voz, {})",
            remuestreo.as_millis(),
            transcript.elapsed.as_millis(),
            a16k.duration_secs(),
            match quieta {
                Some(s) => format!("{s} s sin usar Whisper"),
                None => "primer dictado".into(),
            }
        );
        if transcript.text.is_empty() {
            return Ok(Some(Resultado::Descartado {
                motivo: Descarte::SinVoz,
            }));
        }
        let repite_la_pista = opciones
            .initial_prompt
            .as_deref()
            .is_some_and(|p| diccionario::es_la_pista(&transcript.text, p));
        if stt::is_hallucination(&transcript.text) || repite_la_pista {
            log::info!("frase fantasma descartada: {:?}", transcript.text);
            return Ok(Some(Resultado::Descartado {
                motivo: Descarte::SinVoz,
            }));
        }
        let mut texto = diccionario::reemplazar(&transcript.text, &self.config.reemplazos);
        if self.config.sin_punto_final {
            texto = diccionario::sin_punto_final(&texto);
        }
        if texto.trim().is_empty() {
            // Todo lo dicho era algo que se borra, como una muletilla.
            return Ok(Some(Resultado::Descartado {
                motivo: Descarte::SinVoz,
            }));
        }
        let espera_ms = soltado.elapsed().as_millis() as u64;
        let pegado = self.pegar(&texto);
        Ok(Some(Resultado::Texto {
            texto,
            audio_ms,
            espera_ms,
            microfono_ms: grabacion.microfono_ms,
            pegado,
            app,
        }))
    }

    #[cfg(windows)]
    fn pegar(&self, texto: &str) -> Pegado {
        self.pegador.pegar(
            texto,
            crate::pegar::Opciones {
                metodo: self.config.metodo_pegado,
                espacio_final: self.config.espacio_final,
                enviar_enter: self.config.enviar_enter,
            },
        )
    }

    #[cfg(windows)]
    fn copiar(&self, texto: &str) -> Pegado {
        self.pegador.copiar(texto)
    }

    #[cfg(not(windows))]
    fn copiar(&self, _texto: &str) -> Pegado {
        Pegado::Error {
            mensaje: "copiar todavía solo funciona en Windows".into(),
        }
    }

    #[cfg(not(windows))]
    fn pegar(&self, _texto: &str) -> Pegado {
        Pegado::Error {
            mensaje: "pegar todavía solo funciona en Windows".into(),
        }
    }
}

#[cfg(windows)]
fn ventana_activa() -> Option<String> {
    crate::pegar::titulo_ventana_activa()
}

#[cfg(not(windows))]
fn ventana_activa() -> Option<String> {
    None
}

/// Carga un modelo y lo "calienta"; devuelve también lo que tardó el calentamiento.
/// Con `gpu` en `false` usa la CPU aunque haya GPU.
pub fn cargar_engine(
    nombre: &str,
    opciones: &stt::Options,
    gpu: bool,
) -> Result<(stt::Engine, Duration)> {
    let ruta = models::path_of(nombre)?;
    if gpu {
        crate::gpu::marcar();
    }
    let resultado = cargar_y_calentar(nombre, &ruta, opciones, gpu);
    if gpu {
        crate::gpu::desmarcar();
    }
    resultado
}

fn cargar_y_calentar(
    nombre: &str,
    ruta: &std::path::Path,
    opciones: &stt::Options,
    gpu: bool,
) -> Result<(stt::Engine, Duration)> {
    let mut engine = crate::registro::con_detalle_nativo(|| stt::Engine::load(ruta, gpu))?;

    // La primera transcripción es lenta (con Vulkan se compilan los shaders: ~7 s en
    // una RTX 5070 Ti). Se hace una de prueba ahora para que no la pague el primer dictado.
    let primera = engine.transcribe(&silencio(), opciones)?;
    // La segunda dice lo que cuesta un trabajo corto ya con todo compilado.
    let calentamiento = engine.transcribe(&silencio(), opciones)?.elapsed;
    log::info!(
        "modelo {nombre} cargado en {} ms ({}), calentamiento {} ms y {} ms",
        engine.load_time.as_millis(),
        if engine.gpu { "GPU" } else { "CPU" },
        primera.elapsed.as_millis(),
        calentamiento.as_millis()
    );
    Ok((engine, calentamiento))
}

/// 1 s de silencio a 16 kHz, para calentar y despertar al modelo.
fn silencio() -> Audio {
    Audio {
        samples: vec![0.0; audio::WHISPER_SAMPLE_RATE as usize],
        sample_rate: audio::WHISPER_SAMPLE_RATE,
    }
}

/// Anota el resultado de un dictado en el registro, sin el texto.
fn anotar(r: &Resultado) {
    match r {
        Resultado::Texto {
            texto,
            audio_ms,
            espera_ms,
            microfono_ms,
            pegado,
            ..
        } => log::info!(
            "dictado: {audio_ms} ms de audio, {} palabras, micrófono {microfono_ms} ms, espera {espera_ms} ms, pegado: {pegado:?}",
            texto.split_whitespace().count()
        ),
        Resultado::Descartado { motivo } => log::info!("dictado descartado: {motivo:?}"),
    }
}

/// Recorta la frase de la prueba de rendimiento con el VAD y la deja a 16 kHz.
fn preparar_rendimiento(audio: Audio, vad: Option<&mut Vad>) -> Result<Audio> {
    if audio.duration_secs() < 3.0 {
        bail!("Grabaste muy poco: leé la frase completa y después tocá \"Terminé\".");
    }
    let mut voz = audio.to_whisper()?;
    if let Some(vad) = vad {
        voz = vad.speech(&voz)?;
    }
    if voz.samples.is_empty() {
        bail!("No se detectó voz. Fijate que el micrófono esté bien elegido y no esté silenciado.");
    }
    Ok(voz)
}

fn emitir_rendimiento(app: &AppHandle, evento: rendimiento::Evento) {
    let _ = app.emit_to("config", "rendimiento", evento);
}

fn publicar_error(app: &AppHandle, e: &anyhow::Error) {
    log::error!("{e:#}");
    publicar(
        app,
        Estado::Error {
            mensaje: format!("{e:#}"),
        },
    );
}

fn publicar(app: &AppHandle, estado: Estado) {
    if let Some(actual) = app.try_state::<EstadoActual>() {
        if let Ok(mut e) = actual.0.lock() {
            *e = estado.clone();
        }
    }
    let _ = app.emit("estado", &estado);
    let con_overlay = app
        .try_state::<ConfigActual>()
        .and_then(|c| c.0.lock().ok().map(|c| c.mostrar_overlay))
        .unwrap_or(true);
    match estado {
        Estado::Grabando { .. } if con_overlay => overlay::mostrar(app),
        Estado::Transcribiendo => {}
        _ => overlay::ocultar(app),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn con_ram_de_sobra_se_recomienda_segun_la_gpu() {
        assert_eq!(elegir_por_defecto(true, 16 * 1024), "large-v3-turbo-q5_0");
        assert_eq!(elegir_por_defecto(false, 16 * 1024), "small");
        // Sin saber la RAM, lo mismo.
        assert_eq!(elegir_por_defecto(true, 0), "large-v3-turbo-q5_0");
    }

    #[test]
    fn con_poca_ram_se_recomienda_uno_que_entre() {
        assert_eq!(elegir_por_defecto(true, 4 * 1024), "small");
        assert_eq!(elegir_por_defecto(false, 1024), "base");
    }
}
