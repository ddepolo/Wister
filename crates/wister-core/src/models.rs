//! Catálogo de modelos GGML de whisper.cpp: dónde se guardan, descarga y verificación.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use sha1::{Digest, Sha1};

const BASE_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";

#[derive(Debug, Clone, Copy)]
pub struct Model {
    /// Nombre corto que se usa en la CLI (`small`, `large-v3-turbo-q5_0`, ...).
    pub name: &'static str,
    pub size_mb: u32,
    /// Memoria aproximada que ocupa cargado: el archivo más los buffers de whisper.cpp.
    pub memory_mb: u32,
    /// SHA-1 publicado en `models/README.md` de whisper.cpp.
    pub sha1: &'static str,
    pub note: &'static str,
}

impl Model {
    pub fn file_name(&self) -> String {
        format!("ggml-{}.bin", self.name)
    }

    pub fn url(&self) -> String {
        format!("{BASE_URL}/{}", self.file_name())
    }

    pub fn path(&self) -> Result<PathBuf> {
        Ok(models_dir()?.join(self.file_name()))
    }

    pub fn is_downloaded(&self) -> bool {
        self.path().map(|p| p.is_file()).unwrap_or(false)
    }

    /// Si entra cómodo en una PC con `ram_mb` de RAM (0 si no se sabe). Windows y los
    /// programas abiertos ya usan la mitad o más: un modelo que pide más de un cuarto
    /// de la RAM hace que el sistema empiece a usar el disco y se vuelva muy lento.
    pub fn fits_in_ram(&self, ram_mb: u64) -> bool {
        ram_mb == 0 || u64::from(self.memory_mb) * 4 <= ram_mb
    }
}

/// Modelos multilingües (sirven para español), de menor a mayor calidad: la prueba de
/// rendimiento y el modelo por defecto dependen de este orden. `tiny` no está a propósito: en las
/// pruebas en español transcribía demasiado mal. Los hashes vienen de
/// <https://github.com/ggml-org/whisper.cpp/blob/master/models/README.md>.
pub const CATALOG: &[Model] = &[
    Model {
        name: "base",
        size_mb: 142,
        memory_mb: 400,
        sha1: "465707469ff3a37a2b9b8d8f89f2f99de7299dac",
        note: "rápido pero se equivoca más; para PCs viejas",
    },
    Model {
        name: "small",
        size_mb: 466,
        memory_mb: 850,
        sha1: "55356645c2b361a969dfd0ef2c5a50d530afd8d5",
        note: "buena calidad; el recomendado si no hay GPU",
    },
    Model {
        name: "medium",
        size_mb: 1533,
        memory_mb: 2100,
        sha1: "fd9727b6e1217c2f614f9b698455c4ffd82463b4",
        note: "mejor que small, pero lento sin GPU",
    },
    Model {
        name: "large-v3-turbo-q5_0",
        size_mb: 547,
        memory_mb: 1100,
        sha1: "e050f7970618a659205450ad97eb95a18d69c9ee",
        note: "la mejor calidad por MB; el recomendado con GPU",
    },
    Model {
        name: "large-v3-turbo",
        size_mb: 1536,
        memory_mb: 2100,
        sha1: "4af2b29d7ec73d781377bfd1758ca957a807e941",
        note: "un poco mejor que turbo-q5_0; para placas de video potentes",
    },
    Model {
        name: "large-v3-q5_0",
        size_mb: 1081,
        memory_mb: 1900,
        sha1: "e6e2ed78495d403bef4b7cff42ef4aaadcfea8de",
        note: "la mejor calidad, y el único grande que traduce; más lento que turbo",
    },
];

pub fn find(name: &str) -> Result<&'static Model> {
    CATALOG.iter().find(|m| m.name == name).ok_or_else(|| {
        let names: Vec<_> = CATALOG.iter().map(|m| m.name).collect();
        anyhow!(
            "modelo desconocido \"{name}\"; los disponibles son: {}",
            names.join(", ")
        )
    })
}

/// Si `name` es un modelo propio: un `.bin` que el usuario puso en la carpeta de modelos.
pub fn is_custom(name: &str) -> bool {
    name.ends_with(".bin")
}

/// Ruta de un modelo del catálogo o de uno propio; falla si no está en la carpeta.
pub fn path_of(name: &str) -> Result<PathBuf> {
    let path = if is_custom(name) {
        // Solo un nombre de archivo: nada de rutas que salgan de la carpeta.
        if Path::new(name).file_name() != Some(name.as_ref()) {
            bail!("nombre de modelo inválido: {name}");
        }
        models_dir()?.join(name)
    } else {
        find(name)?.path()?
    };
    if !path.is_file() {
        bail!("falta el modelo {name}: descargalo en Configuración");
    }
    // whisper.cpp cierra el programa si se le da otra cosa (por ejemplo el VAD de Silero,
    // que también es un `.bin` de ggml).
    if is_custom(name) && !is_whisper_file(&path) {
        bail!("{name} no es un modelo de Whisper");
    }
    Ok(path)
}

/// Si el archivo es un modelo de Whisper en formato GGML: la marca `ggml` y después el
/// tamaño del vocabulario, que en todos los Whisper multilingües ronda los 51.865 tokens.
pub fn is_whisper_file(path: &Path) -> bool {
    let mut cabecera = [0u8; 8];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut cabecera))
        .is_ok()
        && is_whisper_header(&cabecera)
}

fn is_whisper_header(cabecera: &[u8; 8]) -> bool {
    let palabra = |i: usize| u32::from_le_bytes(cabecera[i..i + 4].try_into().unwrap());
    palabra(0) == 0x6767_6d6c && (51_000..=52_000).contains(&palabra(4))
}

/// Modelos propios: los `.bin` de la carpeta de modelos que no son del catálogo, con su
/// tamaño en MB. Se pueden bajar de Hugging Face (por ejemplo, un Whisper ajustado
/// para un idioma); no se verifican.
pub fn custom() -> Vec<(String, u32)> {
    let Ok(dir) = models_dir().and_then(|d| Ok(fs::read_dir(d)?)) else {
        return Vec::new();
    };
    let del_catalogo: Vec<String> = CATALOG.iter().map(Model::file_name).collect();
    let mut propios: Vec<(String, u32)> = dir
        .flatten()
        .filter_map(|e| {
            let nombre = e.file_name().into_string().ok()?;
            let meta = e.metadata().ok()?;
            (meta.is_file()
                && is_custom(&nombre)
                && !del_catalogo.contains(&nombre)
                && is_whisper_file(&e.path()))
            .then_some((nombre, (meta.len() / (1024 * 1024)) as u32))
        })
        .collect();
    propios.sort();
    propios
}

/// `%LOCALAPPDATA%\Wister\models` en Windows, `~/.local/share/wister/models` en Linux.
/// Se puede cambiar con la variable de entorno `WISTER_MODELS_DIR`.
pub fn models_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("WISTER_MODELS_DIR") {
        return Ok(PathBuf::from(dir));
    }
    let dirs = directories::ProjectDirs::from("", "", "Wister")
        .context("no se pudo determinar la carpeta de datos del usuario")?;
    Ok(dirs.data_local_dir().join("models"))
}

/// Resuelve un modelo por nombre del catálogo o, si existe, por ruta a un `.bin`.
pub fn resolve(name_or_path: &str) -> Result<PathBuf> {
    let as_path = Path::new(name_or_path);
    if as_path.is_file() {
        return Ok(as_path.to_path_buf());
    }
    let model = find(name_or_path)?;
    let path = model.path()?;
    if !path.is_file() {
        bail!(
            "el modelo \"{}\" no está descargado; corré `wister download {}`",
            model.name,
            model.name
        );
    }
    Ok(path)
}

/// Descarga un modelo a la carpeta de modelos, reanudando si quedó una descarga a medias,
/// y verifica su SHA-1. `on_progress` recibe (bytes descargados, total si se conoce).
pub fn download(model: &Model, mut on_progress: impl FnMut(u64, Option<u64>)) -> Result<PathBuf> {
    let dest = model.path()?;
    if dest.is_file() {
        return Ok(dest);
    }
    fs::create_dir_all(dest.parent().unwrap())?;
    let part = dest.with_extension("bin.part");
    let already = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);

    let client = reqwest::blocking::Client::builder()
        .timeout(None)
        .user_agent(concat!("wister/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let mut request = client.get(model.url());
    if already > 0 {
        request = request.header(reqwest::header::RANGE, format!("bytes={already}-"));
    }
    let mut response = request
        .send()
        .with_context(|| format!("no se pudo conectar a {}", model.url()))?
        .error_for_status()?;

    // Si el servidor ignora el Range, se empieza de cero.
    let resumed = response.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    let mut downloaded = if resumed { already } else { 0 };
    let total = response.content_length().map(|len| len + downloaded);
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(resumed)
        .truncate(!resumed)
        .open(&part)?;

    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = response.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        downloaded += n as u64;
        on_progress(downloaded, total);
    }
    file.sync_all()?;
    drop(file);

    let actual = sha1_file(&part)?;
    if actual != model.sha1 {
        fs::remove_file(&part)?;
        bail!(
            "el SHA-1 de {} no coincide (esperado {}, obtenido {actual}); se borró la descarga",
            model.file_name(),
            model.sha1
        );
    }
    fs::rename(&part, &dest)?;
    Ok(dest)
}

pub fn sha1_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha1::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_de_archivo_conocido() {
        let path = std::env::temp_dir().join(format!("wister-sha1-{}", std::process::id()));
        fs::write(&path, b"abc").unwrap();
        assert_eq!(
            sha1_file(&path).unwrap(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn catalogo_consistente() {
        for m in CATALOG {
            assert_eq!(m.sha1.len(), 40, "{}", m.name);
            assert!(find(m.name).is_ok());
        }
        assert!(find("inexistente").is_err());
    }

    #[test]
    fn solo_las_cabeceras_de_whisper_son_modelos() {
        // Primeros bytes de ggml-base.bin y de ggml-silero-v6.2.0.bin.
        let whisper = [0x6c, 0x6d, 0x67, 0x67, 0x99, 0xca, 0x00, 0x00];
        let silero = [0x6c, 0x6d, 0x67, 0x67, 0x0a, 0x00, 0x00, 0x00];
        assert!(is_whisper_header(&whisper));
        assert!(!is_whisper_header(&silero));
        assert!(!is_whisper_header(b"PK\x03\x04xxxx"));
    }

    #[test]
    fn un_modelo_propio_no_puede_salir_de_la_carpeta() {
        assert!(is_custom("ggml-medium-es.bin"));
        assert!(!is_custom("small"));
        let error = path_of("../otro.bin").unwrap_err().to_string();
        assert!(error.contains("inválido"), "{error}");
    }

    #[test]
    fn el_modelo_grande_no_entra_comodo_en_8_gb() {
        // Windows informa algo menos que lo instalado: 8 GB son unos 7.600 MB.
        let ram = 7600;
        assert!(find("large-v3-turbo-q5_0").unwrap().fits_in_ram(ram));
        assert!(!find("large-v3-turbo").unwrap().fits_in_ram(ram));
        assert!(find("large-v3-turbo").unwrap().fits_in_ram(16 * 1024));
    }

    #[test]
    fn sin_saber_la_ram_no_se_avisa() {
        assert!(CATALOG.iter().all(|m| m.fits_in_ram(0)));
    }
}
