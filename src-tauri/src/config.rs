//! Configuración persistente (`config.json` en la carpeta de configuración de la app)
//! y los comandos que usa la ventana de configuración.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt;
use wister_core::{audio, models};

use crate::diccionario::Reemplazo;
use crate::dictado::{self, CanalDictado, Mensaje};
use crate::hotkey;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// `None`: el recomendado según se use la GPU o no.
    pub modelo: Option<String>,
    /// `None`: el micrófono predeterminado de Windows.
    pub microfono: Option<String>,
    /// Código de idioma de Whisper ("es", "en"...) o "auto".
    pub idioma: String,
    /// Si ya se completó el asistente de primer uso. Falta en las configuraciones
    /// anteriores al asistente, y entonces vale `false`: se muestra una vez.
    pub asistente_completo: bool,
    pub mostrar_overlay: bool,
    /// Sonido corto al confirmarse la grabación y al soltar el atajo.
    pub sonidos: bool,
    /// Teclas del atajo (códigos virtuales de Windows, con lado).
    pub atajo: Vec<u32>,
    /// Un toque corto al atajo deja grabando hasta el próximo toque (ver `hotkey`).
    pub manos_libres: bool,
    /// Si cada dictado se guarda en el historial (`historial.db`).
    pub guardar_historial: bool,
    /// Palabras del diccionario personal, que se le pasan a Whisper como pista.
    pub vocabulario: Vec<String>,
    /// Cambios que se aplican al texto transcripto, en orden.
    pub reemplazos: Vec<Reemplazo>,
    /// Sacar el punto que Whisper pone al final (queda raro en los chats).
    pub sin_punto_final: bool,
    /// Transcribir con la placa de video si hay una compatible (si no, con el procesador).
    pub usar_gpu: bool,
    pub tema: Tema,
    /// Ver en GitHub si hay una versión nueva al abrir Wister y una vez por día.
    pub buscar_actualizaciones: bool,
    /// Minutos sin dictar después de los que se libera el modelo de la memoria (0: nunca).
    pub liberar_modelo_min: u32,
    pub metodo_pegado: MetodoPegado,
    /// Agregar un espacio después del texto pegado.
    pub espacio_final: bool,
    /// Apretar `Enter` después de pegar (para mandar el mensaje en un chat).
    pub enviar_enter: bool,
    pub posicion_overlay: PosicionOverlay,
    /// Segundo atajo, que dicta traduciendo al inglés (vacío: no hay).
    pub atajo_traducir: Vec<u32>,
    /// Modelo para el atajo de traducir. `None`: el mismo que para dictar.
    pub modelo_traducir: Option<String>,
}

/// Con qué teclas se pega el texto.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetodoPegado {
    #[default]
    CtrlV,
    /// Anda en las consolas (Windows Terminal, CMD, PowerShell), donde `Ctrl+V` a veces no.
    ShiftInsert,
    CtrlShiftV,
    /// Dejar el texto en el portapapeles, sin pegarlo.
    SoloCopiar,
}

/// Dónde aparece la onda mientras se graba.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PosicionOverlay {
    #[default]
    Abajo,
    Arriba,
}

/// Colores de la ventana. `Automatico` sigue el modo de las apps de Windows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tema {
    #[default]
    Automatico,
    Claro,
    Oscuro,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            modelo: None,
            microfono: None,
            idioma: "es".into(),
            asistente_completo: false,
            mostrar_overlay: true,
            sonidos: false,
            atajo: hotkey::ATAJO_POR_DEFECTO.to_vec(),
            manos_libres: false,
            guardar_historial: true,
            vocabulario: Vec::new(),
            reemplazos: Vec::new(),
            sin_punto_final: false,
            usar_gpu: true,
            tema: Tema::Automatico,
            buscar_actualizaciones: true,
            liberar_modelo_min: 0,
            metodo_pegado: MetodoPegado::CtrlV,
            espacio_final: false,
            enviar_enter: false,
            posicion_overlay: PosicionOverlay::Abajo,
            atajo_traducir: Vec::new(),
            modelo_traducir: None,
        }
    }
}

impl Config {
    /// Descarta un modelo que ya no está en el catálogo (por ejemplo `tiny`, que se sacó)
    /// o un modelo propio que se borró: en ese caso se usa el recomendado.
    fn validar(mut self) -> Self {
        let invalido = |m: &str| {
            if models::is_custom(m) {
                models::path_of(m).is_err()
            } else {
                models::find(m).is_err()
            }
        };
        if self.modelo.as_deref().is_some_and(invalido) {
            self.modelo = None;
        }
        if self.modelo_traducir.as_deref().is_some_and(invalido) {
            self.modelo_traducir = None;
        }
        if !hotkey::atajo_valido(&self.atajo) {
            self.atajo = hotkey::ATAJO_POR_DEFECTO.to_vec();
        }
        if !hotkey::atajo_traducir_valido(&self.atajo_traducir, &self.atajo) {
            self.atajo_traducir.clear();
        }
        self
    }
}

fn ruta(app: &AppHandle) -> Result<PathBuf> {
    Ok(app
        .path()
        .app_config_dir()
        .context("no se encontró la carpeta de configuración")?
        .join("config.json"))
}

/// Lee la configuración. Si no existe o está rota, usa la de por defecto: la app
/// tiene que arrancar igual.
pub fn cargar(app: &AppHandle) -> Config {
    let leida = ruta(app).and_then(|p| {
        let texto = std::fs::read_to_string(&p)?;
        Ok(serde_json::from_str(&texto)?)
    });
    leida
        .unwrap_or_else(|e| {
            if !e.chain().any(|c| {
                c.downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
            }) {
                log::warn!("configuración inválida, se usa la de por defecto: {e:#}");
            }
            Config::default()
        })
        .validar()
}

pub fn guardar(app: &AppHandle, config: &Config) -> Result<()> {
    let p = ruta(app)?;
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("no se pudo crear {}", dir.display()))?;
    }
    std::fs::write(&p, serde_json::to_string_pretty(config)?)
        .with_context(|| format!("no se pudo guardar {}", p.display()))
}

/// El tema de la barra de título. La página lo sigue sola: Tauri le pasa el tema de la
/// ventana a WebView2, y `prefers-color-scheme` cambia con él.
pub fn aplicar_tema(app: &AppHandle, tema: Tema) {
    let tema = match tema {
        Tema::Automatico => None,
        Tema::Claro => Some(tauri::Theme::Light),
        Tema::Oscuro => Some(tauri::Theme::Dark),
    };
    if let Some(ventana) = app.get_webview_window("config") {
        let _ = ventana.set_theme(tema);
    }
}

/// La configuración vigente, compartida entre los comandos.
///
/// Se registra en el `setup`, pero Tauri crea las ventanas de `tauri.conf.json` antes:
/// en release la UI carga tan rápido que puede llamar a los comandos antes de que
/// exista. Por eso los comandos usan `try_state` y no `State`.
pub struct ConfigActual(pub Mutex<Config>);

#[tauri::command]
pub fn obtener_config(app: AppHandle) -> Config {
    app.try_state::<ConfigActual>()
        .and_then(|actual| actual.0.lock().ok().map(|c| c.clone()))
        .unwrap_or_else(|| cargar(&app))
}

const ATAJO_INVALIDO: &str = "Un atajo usa Ctrl, Shift, Alt o teclas F, o Ctrl o Alt con una \
     letra, un número o el espacio (Ctrl+V no, porque Wister pega con él).";

#[tauri::command]
pub fn guardar_config(app: AppHandle, config: Config) -> Result<(), String> {
    if !hotkey::atajo_valido(&config.atajo) {
        return Err(ATAJO_INVALIDO.into());
    }
    if !hotkey::atajo_traducir_valido(&config.atajo_traducir, &config.atajo) {
        return Err(format!(
            "el atajo para traducir tiene que ser distinto del principal. {ATAJO_INVALIDO}"
        ));
    }
    // Antes de guardar: si otro programa ya usa la combinación, no se guarda.
    #[cfg(windows)]
    hotkey::configurar(&config.atajo, &config.atajo_traducir, config.manos_libres)?;
    guardar(&app, &config).map_err(|e| format!("{e:#}"))?;
    aplicar_tema(&app, config.tema);
    // Si Wister todavía está arrancando, el hilo de dictado va a leer el archivo recién guardado.
    if let Some(actual) = app.try_state::<ConfigActual>() {
        if let Ok(mut c) = actual.0.lock() {
            *c = config.clone();
        }
    }
    // La ventana se entera de los cambios que vienen de la bandeja (micrófono, idioma), y
    // la bandeja, de los que vienen de la ventana.
    let _ = app.emit("config", &config);
    crate::bandeja::actualizar(&app);
    if let Some(canal) = app.try_state::<CanalDictado>() {
        let _ = canal.0.send(Mensaje::Config(config));
    }
    Ok(())
}

#[derive(Serialize)]
pub struct ModeloInfo {
    nombre: String,
    mb: u32,
    nota: &'static str,
    descargado: bool,
    recomendado: bool,
    /// Un `.bin` que puso el usuario, fuera del catálogo.
    propio: bool,
    /// Si no entra cómodo en la RAM de esta PC, por qué.
    aviso_ram: Option<String>,
}

#[tauri::command]
pub fn listar_modelos(app: AppHandle) -> Vec<ModeloInfo> {
    let usar_gpu = obtener_config(app).usar_gpu;
    let recomendado = dictado::modelo_por_defecto(usar_gpu);
    let ram_mb = crate::sistema::ram_mb();
    let mut lista: Vec<ModeloInfo> = models::CATALOG
        .iter()
        .map(|m| ModeloInfo {
            nombre: m.name.into(),
            mb: m.size_mb,
            nota: m.note,
            descargado: m.is_downloaded(),
            recomendado: m.name == recomendado,
            propio: false,
            aviso_ram: (!m.fits_in_ram(ram_mb)).then(|| aviso_ram(m.memory_mb, ram_mb)),
        })
        .collect();
    lista.extend(models::custom().into_iter().map(|(nombre, mb)| {
        // Lo que ocupa cargado se estima como en el catálogo: el archivo y un tanto más.
        let memoria = mb + mb / 2 + 200;
        let modelo = models::Model {
            name: "",
            size_mb: mb,
            memory_mb: memoria,
            sha1: "",
            note: "",
        };
        ModeloInfo {
            nombre,
            mb,
            nota: "modelo propio, de la carpeta de modelos",
            descargado: true,
            recomendado: false,
            propio: true,
            aviso_ram: (!modelo.fits_in_ram(ram_mb)).then(|| aviso_ram(memoria, ram_mb)),
        }
    }));
    lista
}

/// Abre la carpeta de modelos en el Explorador, para agregar modelos propios.
#[tauri::command]
pub fn abrir_carpeta_modelos() -> Result<(), String> {
    let dir = models::models_dir().map_err(|e| format!("{e:#}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    std::process::Command::new("explorer")
        .arg(&dir)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn aviso_ram(necesita_mb: u32, ram_mb: u64) -> String {
    let necesita = format!("{:.1}", f64::from(necesita_mb) / 1024.0).replace('.', ",");
    // Windows informa algo menos que lo instalado (8 GB quedan en 7,4): se redondea para arriba.
    let tiene = (ram_mb as f64 / 1024.0).ceil();
    format!("Usa unos {necesita} GB de RAM y esta PC tiene {tiene} GB: puede ponerla muy lenta.")
}

#[derive(Serialize)]
pub struct Microfono {
    nombre: String,
    predeterminado: bool,
}

#[tauri::command]
pub fn listar_microfonos() -> Result<Vec<Microfono>, String> {
    let dispositivos = audio::list_input_devices().map_err(|e| format!("{e:#}"))?;
    Ok(dispositivos
        .into_iter()
        .map(|d| Microfono {
            nombre: d.name,
            predeterminado: d.is_default,
        })
        .collect())
}

/// Evento `descarga`.
#[derive(Clone, Serialize)]
#[serde(tag = "tipo", rename_all = "snake_case")]
enum Descarga {
    Progreso {
        modelo: String,
        bajado: u64,
        total: Option<u64>,
    },
    Lista {
        modelo: String,
    },
    Error {
        modelo: String,
        mensaje: String,
    },
}

/// Modelos que se están descargando, para no bajar dos veces el mismo a la vez.
#[derive(Default)]
pub struct Descargas(Mutex<HashSet<String>>);

/// Arranca la descarga en otro hilo y vuelve enseguida; el avance llega por el evento `descarga`.
#[tauri::command]
pub fn descargar_modelo(
    app: AppHandle,
    nombre: String,
    descargas: State<Descargas>,
) -> Result<(), String> {
    let modelo = models::find(&nombre).map_err(|e| format!("{e:#}"))?;
    if !descargas
        .0
        .lock()
        .map(|mut d| d.insert(nombre.clone()))
        .unwrap_or(false)
    {
        return Ok(());
    }
    let dictado = app.try_state::<CanalDictado>().map(|c| c.0.clone());
    std::thread::Builder::new()
        .name(format!("wister-descarga-{nombre}"))
        .spawn(move || {
            // Un evento cada 150 ms alcanza para la barra de progreso.
            let mut ultimo = Instant::now() - Duration::from_secs(1);
            let resultado = models::download(modelo, |bajado, total| {
                if ultimo.elapsed() >= Duration::from_millis(150) {
                    ultimo = Instant::now();
                    let _ = app.emit(
                        "descarga",
                        Descarga::Progreso {
                            modelo: nombre.clone(),
                            bajado,
                            total,
                        },
                    );
                }
            });
            let evento = match resultado {
                Ok(_) => {
                    if let Some(d) = &dictado {
                        let _ = d.send(Mensaje::ModeloDescargado);
                    }
                    Descarga::Lista {
                        modelo: nombre.clone(),
                    }
                }
                Err(e) => Descarga::Error {
                    modelo: nombre.clone(),
                    mensaje: format!("{e:#}"),
                },
            };
            if let Some(d) = app.try_state::<Descargas>() {
                if let Ok(mut d) = d.0.lock() {
                    d.remove(&nombre);
                }
            }
            let _ = app.emit("descarga", evento);
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Abre el micrófono solo para mostrar su nivel (evento `nivel_prueba`), sin grabar.
#[tauri::command]
pub fn probar_microfono(app: AppHandle, nombre: Option<String>) {
    if let Some(canal) = app.try_state::<CanalDictado>() {
        let _ = canal.0.send(Mensaje::ProbarMicrofono(nombre));
    }
}

#[tauri::command]
pub fn detener_prueba_microfono(app: AppHandle) {
    if let Some(canal) = app.try_state::<CanalDictado>() {
        let _ = canal.0.send(Mensaje::DetenerPrueba);
    }
}

/// Mientras la configuración captura un atajo nuevo, el actual no tiene que dictar.
#[tauri::command]
pub fn pausar_atajo(pausado: bool) {
    #[cfg(windows)]
    hotkey::pausar(pausado);
    #[cfg(not(windows))]
    let _ = pausado;
}

/// Si Wister arranca al iniciar sesión (clave `Run` del registro del usuario).
#[tauri::command]
pub fn autoarranque(app: AppHandle) -> Result<bool, String> {
    app.autolaunch().is_enabled().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn cambiar_autoarranque(app: AppHandle, activo: bool) -> Result<(), String> {
    let autolaunch = app.autolaunch();
    if activo {
        autolaunch.enable()
    } else {
        autolaunch.disable()
    }
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_aviso_de_ram_muestra_los_gb_como_en_windows() {
        assert_eq!(
            aviso_ram(2100, 7600),
            "Usa unos 2,1 GB de RAM y esta PC tiene 8 GB: puede ponerla muy lenta."
        );
    }

    #[test]
    fn config_vacia_usa_valores_por_defecto() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c, Config::default());
        assert_eq!(c.idioma, "es");
    }

    #[test]
    fn una_config_anterior_al_asistente_lo_muestra() {
        let vieja = r#"{"modelo": "small", "microfono": null, "idioma": "es"}"#;
        let c: Config = serde_json::from_str(vieja).unwrap();
        assert!(!c.asistente_completo);
        assert_eq!(c.modelo.as_deref(), Some("small"));
    }

    #[test]
    fn una_config_vieja_toma_los_valores_nuevos_por_defecto() {
        let vieja = r#"{"modelo": null, "microfono": null, "idioma": "es"}"#;
        let c: Config = serde_json::from_str(vieja).unwrap();
        assert!(c.mostrar_overlay);
        assert!(!c.sonidos);
        assert_eq!(c.atajo, hotkey::ATAJO_POR_DEFECTO);
        assert!(!c.manos_libres);
        assert!(c.guardar_historial);
        assert!(c.vocabulario.is_empty());
        assert!(c.reemplazos.is_empty());
        assert!(!c.sin_punto_final);
        assert!(c.usar_gpu);
        assert_eq!(c.tema, Tema::Automatico);
        assert!(c.buscar_actualizaciones);
        assert_eq!(c.liberar_modelo_min, 0);
        assert_eq!(c.metodo_pegado, MetodoPegado::CtrlV);
        assert!(!c.espacio_final);
        assert!(!c.enviar_enter);
        assert_eq!(c.posicion_overlay, PosicionOverlay::Abajo);
        assert!(c.atajo_traducir.is_empty());
        assert_eq!(c.modelo_traducir, None);
    }

    #[test]
    fn un_atajo_invalido_vuelve_al_de_por_defecto() {
        let c = Config {
            atajo: vec![0x41],
            ..Config::default()
        };
        assert_eq!(c.validar().atajo, hotkey::ATAJO_POR_DEFECTO);
    }

    #[test]
    fn un_atajo_para_traducir_igual_al_principal_se_saca() {
        let c = Config {
            atajo_traducir: hotkey::ATAJO_POR_DEFECTO.to_vec(),
            ..Config::default()
        };
        assert!(c.validar().atajo_traducir.is_empty());
    }

    #[test]
    fn un_modelo_que_ya_no_existe_vuelve_al_recomendado() {
        let c = Config {
            modelo: Some("tiny".into()),
            ..Config::default()
        };
        assert_eq!(c.validar().modelo, None);
        let c = Config {
            modelo: Some("small".into()),
            ..Config::default()
        };
        assert_eq!(c.validar().modelo.as_deref(), Some("small"));
        let c = Config {
            modelo_traducir: Some("tiny".into()),
            ..Config::default()
        };
        assert_eq!(c.validar().modelo_traducir, None);
    }

    #[test]
    fn config_ida_y_vuelta() {
        let c = Config {
            modelo: Some("small".into()),
            microfono: Some("Blue Yeti".into()),
            idioma: "auto".into(),
            asistente_completo: true,
            mostrar_overlay: false,
            sonidos: true,
            atajo: vec![0xA3],
            manos_libres: true,
            guardar_historial: false,
            vocabulario: vec!["Wister".into(), "Tauri".into()],
            reemplazos: vec![Reemplazo {
                buscar: "Chat GPT".into(),
                reemplazar: "ChatGPT".into(),
            }],
            sin_punto_final: true,
            usar_gpu: false,
            tema: Tema::Oscuro,
            buscar_actualizaciones: false,
            liberar_modelo_min: 10,
            metodo_pegado: MetodoPegado::ShiftInsert,
            espacio_final: true,
            enviar_enter: true,
            posicion_overlay: PosicionOverlay::Arriba,
            atajo_traducir: vec![0xA2, 0xA4],
            modelo_traducir: Some("large-v3-q5_0".into()),
        };
        let texto = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Config>(&texto).unwrap(), c);
    }
}
