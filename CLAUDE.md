# CLAUDE.md

Contexto del proyecto para Claude Code (y para cualquiera que se sume). Leelo entero antes de tocar código. El diseño detallado, con los porqués, está en [`docs/arquitectura.md`](docs/arquitectura.md).

## Qué es Wister

Dictado por voz **libre y local** para **Windows**: mantenés apretado un atajo (`Ctrl` + `Shift` izquierdos por defecto), hablás, soltás, y el texto transcripto se pega en la app que tiene el foco. La transcripción corre en la PC con Whisper (whisper.cpp), sin nube, sin cuentas y sin telemetría.

Principios que no se negocian:

- **Todo local**: el audio y el texto no salen de la PC.
- **Red mínima y sin datos del usuario**: bajar modelos cuando el usuario lo pide y, si "Buscar actualizaciones automáticamente" está prendida (lo está por defecto), pedir `latest.json` a GitHub al abrir y una vez por día. Nada más, y nunca se manda nada del usuario.
- **Licencia GPL-3.0-or-later** (`LICENSE`): cualquier derivado tiene que seguir siendo libre.

## Convenciones

- **Idioma**: la documentación, los comentarios, los mensajes de error y la interfaz van en **español rioplatense** (voseo: "tenés", "corré", "fijate"). Los **mensajes de commit van en inglés**.
- **Plataforma**: Windows primero. macOS y Linux quedan para más adelante, pero el código no debería cerrarles la puerta: lo específico de Windows va detrás de `#[cfg(windows)]` y el resto compila en Linux (CI lo verifica).
- Errores con `anyhow` y `.context("mensaje en español")`. Los mensajes para el usuario dicen qué hacer ("descargalo en Configuración").
- Tests unitarios en el mismo archivo (`#[cfg(test)] mod tests`), con nombres en español que describen el comportamiento (`un_toque_corto_se_descarta`). La lógica se separa de Win32 para poder testearla (por ejemplo, `hotkey::Detector`).
- Comentarios solo donde explican un *por qué* que no es obvio.
- Avanzar en pasos chicos y verificables. Lo que no se puede testear automáticamente (atajo, pegado, overlay) se prueba en la app antes de dar un paso por terminado.

## Decisiones tomadas (no volver a discutirlas sin motivo)

| Tema | Decisión | Por qué |
|---|---|---|
| Stack | **Tauri 2 + Rust**, con la UI en **Svelte 5 + TypeScript** (Vite) | Binario nativo liviano, whisper.cpp embebido, sin Python ni servidor aparte; la UI es chica y Svelte da el bundle más liviano |
| Motor STT | **whisper.cpp vía `whisper-rs`**, modelos GGML | Corre en CPU y GPU |
| GPU | **Vulkan** por defecto; CUDA como opción de compilación | Vulkan funciona en NVIDIA, AMD e Intel; las DLL de CUDA pesan cientos de MB |
| Instalador | **Uno solo**, con `vulkan-1.dll` cargada de forma diferida (`/DELAYLOAD`) y "Usar la placa de video" en Configuración | Sin drivers no existe `vulkan-1.dll` y el ejecutable no abriría; con la carga diferida sigue con la CPU. Hasta la 0.3.0 había uno de solo CPU |
| Atajo global | **Raw Input** (`RIDEV_INPUTSINK`), no `tauri-plugin-global-shortcut` ni hook `WH_KEYBOARD_LL`; `RegisterHotKey` solo para reservar los atajos con tecla común | Hay que detectar el *soltado* de atajos de solo modificadores y distinguir izquierda/derecha. El hook se descartó porque cualquier programa con un hook más nuevo puede dejarlo sin teclas |
| Atajo por defecto | **`Ctrl` + `Shift` izquierdos**; configurable con `Ctrl`/`Shift`/`Alt`, F1–F24, o `Ctrl`/`Alt` + una letra, número o espacio | No abre el menú Inicio. Las teclas de solo modificadores no se tragan: tocar otra tecla cancela (así `Ctrl+Shift+T` sigue andando) y un toque de menos de 300 ms se descarta. Las combinaciones con tecla común se reservan con `RegisterHotKey`. `Win` no se permite: Raw Input no puede evitar que abra Inicio |
| Insertar texto | Portapapeles + `Ctrl+V` con `SendInput`, restaurando el contenido anterior y excluyéndolo del historial de `Win+V` | Rápido y respeta Unicode |
| Overlay | Ventana Tauri transparente con `WS_EX_NOACTIVATE`, mostrada con `ShowWindow` nativo | No puede robarle el foco a la app destino |
| Verificación de modelos | **SHA-1** publicado en `models/README.md` de whisper.cpp | Es el hash oficial que existe; no inventar otros |
| Ventana del codificador | **30 s completos** (sin `audio_ctx`) | Achicarla al largo del audio era 2,4–3,2× más rápido en CPU, pero con `turbo` escribía cualquier cosa y en GPU compilaba shaders por tamaño. Descartado |
| Actualizaciones | Aviso automático (al abrir y cada 24 h), **prendido por defecto** y apagable; instalar lo decide siempre el usuario | Sin aviso, casi nadie se enteraría de las versiones nuevas. Solo se pide `latest.json`. Las betas se publican como pre-release para que el actualizador no las ofrezca |
| Sampling | Greedy (`best_of: 1`) | Para dictado alcanza y es bastante más rápido que beam search |
| Modelos | `base`, `small`, `medium`, `large-v3-turbo-q5_0`, `large-v3-turbo`, `large-v3-q5_0`, más `.bin` propios; **sin `tiny`** | `tiny` transcribe muy mal en español. Recomendado: `turbo-q5_0` con GPU, `small` sin GPU. El orden del catálogo es de menor a mayor calidad |
| Traducir | Segundo atajo opcional con `translate` de Whisper (solo al inglés) | Los turbo no traducen: se entrenaron sin datos de traducción |

## Estado

**Versión 0.6.1**: dictado push-to-talk completo (atajo con modificadores, teclas F o `Ctrl`/`Alt` + letra, número o espacio, grabación, transcripción, pegado), con modo manos libres opcional (un toque empieza, otro termina, `Esc` cancela), un segundo atajo opcional que traduce al inglés (con su propio modelo si se quiere), modelos propios, liberar el modelo tras un rato sin dictar, varias formas de pegar (`Ctrl+V`, `Shift+Insert`, `Ctrl+Shift+V`, solo copiar, espacio final, `Enter`), VAD, overlay, ventana con barra lateral (Inicio con estadísticas, Historial en SQLite, Diccionario con vocabulario, reemplazos y comandos de voz, Configuración), asistente de primer uso, micrófono, su volumen e idioma (también desde la bandeja), tema claro/oscuro/automático, aviso de versión nueva, copiar el último dictado desde la bandeja, registro de funcionamiento, prueba de rendimiento y exportar diagnóstico, aviso de RAM al elegir un modelo, actualización con un botón y un solo instalador NSIS en GitHub Releases (Vulkan, con la CPU si no hay drivers o si se apaga "Usar la placa de video"). El detalle está en `CHANGELOG.md`.

Cancelar un dictado con `Esc` ya funciona: cualquier otra tecla apretada mientras se graba lo cancela.

Pendiente para la 0.7.0:

1. **Instaladores firmados** (ya se compilan en GitHub Actions) con SignPath Foundation (gratis para proyectos libres; firma solo lo compilado en CI). Arrancar la postulación temprano, porque tarda.

Más adelante: post-procesado con un LLM local, estilos por app, macOS y Linux.

## Estructura

```
Cargo.toml                 workspace (versión, licencia y perfiles compartidos)
crates/wister-core/        lib: audio.rs, models.rs, stt.rs, vad.rs (sin Tauri; el modelo de VAD está en assets/)
crates/wister-cli/         bin `wister`: CLI para probar y medir
src-tauri/                 app Tauri (bin `wister-app`): hotkey, dictado, pegar, overlay, bandeja, config, diccionario, volumen, historial, sonidos, registro, sistema, rendimiento, diagnostico
src/                       UI en Svelte 5: App (barra lateral), Inicio, Historial, Diccionario, Configuracion, Rendimiento, Asistente, Overlay; estilos.css y tipos.ts
scripts/                   dev.ps1, build.ps1, logo.py
docs/arquitectura.md       diseño, módulos y decisiones
docs/fase-0.md             compilación, CLI y mediciones de modelos
.github/workflows/ci.yml   Linux: fmt, clippy -D warnings, tests · Windows: tests, build de la CLI
.github/workflows/release.yml  instalador con release.ps1: borrador de release al pushear un tag v*, o artefacto si se corre a mano
```

## Comandos

```powershell
npm install                     # una vez
.\scripts\dev.ps1               # app en modo desarrollo con Vulkan (-Cpu para solo CPU)
.\scripts\build.ps1             # instalador NSIS en C:\wr\release\bundle\nsis\ (-Cpu para solo CPU, para probar)
.\scripts\release.ps1           # el instalador + latest.json en publicar\v<versión> (-Prueba, -Beta)
npm run check                   # svelte-check
cargo fmt
cargo clippy --all-targets -- -D warnings   # CI falla con cualquier warning
cargo test
```

Antes de pushear: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test` y `npm run check`.

Fuera de los scripts, para compilar whisper.cpp en Windows hacen falta las variables que arman `dev.ps1`/`build.ps1` (ver "Notas técnicas"). La CLI se usa así: `cargo build --release -p wister-cli --features vulkan` y después `wister bench --file audio.wav` (más en `docs/fase-0.md`).

Requisitos en Windows: Rust (MSVC), Visual Studio Build Tools (C++), CMake, LLVM, Node.js 24+ y, para GPU, el Vulkan SDK. En Linux (CI): `libasound2-dev` para cpal y, para Tauri, `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev`. `tauri::generate_context!` necesita el frontend compilado en `dist/` (`npm run build`).

## Notas técnicas

Trampas que ya costaron tiempo:

- **whisper.cpp sin `/O2` en MSVC**: el crate `cmake` reemplaza `CMAKE_C_FLAGS_RELEASE` por los flags de `cc`, que no traen `/O2` (~8x más lento en CPU). Se define `CMAKE_C_FLAGS_RELEASE` y `CMAKE_CXX_FLAGS_RELEASE` = `/MD /O2 /Ob2 /DNDEBUG` (whisper-rs-sys le pasa a CMake cualquier `CMAKE_*`, `GGML_*` o `WHISPER_*`). Después de cambiarlas: `cargo clean -p whisper-rs-sys`, porque el build script no se vuelve a ejecutar solo. Falta ver si en Linux pasa lo mismo con `-O3`.
- **Vulkan y MAX_PATH**: `vulkan-shaders-gen` queda tan anidado en `target\` que MSBuild falla (`FTK1011`, `MSB8066`). Se usa `CARGO_TARGET_DIR=C:\wt`. Si se corta una compilación de Vulkan a la mitad puede quedar un shader generado truncado (`error C1075` en `mul_mm.comp.cpp`): `cargo clean -p whisper-rs-sys` con ese target.
- **CPU portable**: con `GGML_NATIVE=OFF` + `GGML_AVX/AVX2/FMA/F16C=ON` el binario funciona en cualquier x64 con AVX2 y no solo en la CPU donde se compiló (CI y `build.ps1 -Cpu`).
- **Perfil dev**: las dependencias y `wister-core` van con `opt-level = 3`, porque los genéricos de rubato se instancian en `wister-core` (en debug el remuestreo de 12 s tardaba 289 ms; optimizado, 5 ms).
- **tauri dev**: cortar la app mientras el watcher recompila puede dejar artefactos mezclados (`LNK2019` con símbolos `anon.*.llvm`): `cargo clean -p wister-core -p wister-app` en ese target. Antes de relanzar, cortar la app, los `cargo`/`rustc` que queden y lo que escuche en el puerto 1420.
- **Actualizaciones**: se firman con la clave de `%USERPROFILE%\.tauri\wister-actualizaciones.key` (fuera del repo; `build.ps1` la toma de ahí). Si se pierde, las versiones instaladas no pueden verificar las nuevas. `latest.json` tiene una entrada por variante (`windows-x86_64` y `windows-x86_64-cpu`); el proceso para publicar está en `docs/arquitectura.md`.
- **Targets**: `dev.ps1` compila en `C:\wt` con las instrucciones nativas de la CPU; `build.ps1`, en `C:\wr` (Vulkan) y `C:\wt-cpu`, con AVX2 fijo. No mezclarlos: whisper.cpp no se recompila solo si cambian las variables `GGML_*`.
- **Build release**: no redirigir la salida de `build.ps1` con `2>&1`, porque PowerShell 5.1 convierte el stderr de node en un error y `$ErrorActionPreference = "Stop"` corta el script.
- **Estado de Tauri**: las ventanas de `tauri.conf.json` se crean antes del `setup`, y en release la UI llama a los comandos antes de que exista el estado que registra el `setup`. Esos comandos usan `try_state`.
- **COM**: `windows-sys` no trae las interfaces COM; para `IAudioEndpointVolume` se usa el crate `windows` 0.62 (el que ya trae Tauri), en un hilo propio con `COINIT_MULTITHREADED`.
- **Overlay**: `show()` de Tauri activa la ventana y, si se muestra por fuera, su `hide()` no hace nada. Se usa `ShowWindow` nativo para las dos cosas.
- **Vulkan diferido**: `vulkan-1.dll` se carga con `/DELAYLOAD` (`src-tauri/build.rs`) y los hooks de `gpu.rs` le dan a whisper.cpp un Vulkan que falla si la DLL no está o si "Usar la placa de video" estaba apagada al arrancar. Nunca llamar a `whisper_rs::vulkan::list_devices` sin pasar por `stt::gpu_devices`: si Vulkan no arrancó, tira una excepción de C++ que aborta.
- **Raw Input**: un solo registro por tipo de dispositivo y por proceso; el de Wister reemplaza el del teclado de tao. Las teclas inyectadas llegan con `hDevice` nulo.
- **`RegisterHotKey`** (atajos con tecla común): la combinación queda atada al hilo que la registra, así que se registra en el hilo del atajo (`WM_RESERVAR`). Cuando la combinación coincide, Windows se traga la tecla común **también para Raw Input** (solo llega cuando se suelta): el `WM_HOTKEY` hace de tecla apretada. No distingue lados (`Ctrl izq.` reserva también `Ctrl der.`).
- **Alt y la barra de menú**: apretar y soltar `Alt` sin otra tecla en el medio activa el menú de la app. Al completar un atajo con `Alt` se inyecta la tecla sin asignar `0xE8`, como hace AutoHotkey.
- **Portapapeles**: el hilo dueño tiene que procesar mensajes siempre (Windows le manda `WM_DESTROYCLIPBOARD` de forma sincrónica). `SendInput` no avisa cuando UIPI lo bloquea: se revisa `TokenElevation` de la ventana activa.
- **Confirmación a los 300 ms**: la grabación arranca al apretar, pero el overlay, el estado "Grabando" y el sonido esperan `DURACION_MINIMA` (el hilo de dictado usa `recv_timeout`).
- **VAD**: whisper.cpp solo aplica su VAD en `whisper_full`, y whisper-rs usa `whisper_full_with_state`, que lo ignora (activarlo en `FullParams` no hace nada). Se usa `WhisperVadContext` aparte (`vad.rs`), con **un solo hilo** (con más es más lento). Silero v6.2.0 viene embebido con `include_bytes!` (excepción en `.gitignore`).
- **whisper-rs 0.16**: `WhisperState` guarda un `Arc` al contexto, así que alcanza con guardar el estado; crearlo es caro y se reutiliza. Con menos de 1 s de audio Whisper inventa: `Engine::transcribe` completa con silencio. La primera transcripción con Vulkan compila shaders (~7 s): se "calienta" al cargar el modelo.
- **rubato 5**: `Fft::new(in, out, 1024, 1, FixedSync::Input)` + `process_all` + `take_data()` devuelve exactamente la longitud esperada.
- **cpal 0.18**: el nombre del dispositivo sale de `device.to_string()`; la selección es por subcadena, sin distinguir mayúsculas.
- **rusqlite**: no implementa `ToSql`/`FromSql` para `u64` ni `usize` (sin features extra): se usan `u32`/`i64`. Guardar en el historial va después de ocultar el overlay, y la base va en WAL con `synchronous = NORMAL` para que cada `INSERT` no espere al disco.
- **reqwest blocking**: tiene 30 s de timeout por defecto; para descargar modelos se desactiva con `.timeout(None)`.
- **Registro**: se usa `log::info!`/`warn!`/`error!`, no `eprintln!` (en release no hay consola y se pierde). Nunca anotar el texto dictado. Los mensajes de whisper.cpp llegan por `log` (feature `log_backend`); los informativos solo se anotan dentro de `registro::con_detalle_nativo`, filtrados por `nativo_util`.
- **Modelos propios**: solo cuentan los `.bin` con la cabecera de Whisper (marca `ggml` y vocabulario de ~51.865). En la carpeta de modelos también está `ggml-silero-v6.2.0.bin` (el VAD), y whisper.cpp aborta el proceso si se lo carga como Whisper.
- Rutas: modelos en `%LOCALAPPDATA%\Wister\data\models` (o `WISTER_MODELS_DIR`), configuración en `%APPDATA%\ar.wister.app\config.json` e historial en `historial.db`, en la misma carpeta. El registro, en `%LOCALAPPDATA%\ar.wister.app\logs\wister.log`. Los comparten la app instalada, la de desarrollo y la CLI.

## Riesgos conocidos

- **UIPI**: no se puede mandar input a ventanas elevadas; el texto queda en el portapapeles y se avisa.
- **Antivirus**: `SendInput` y la lectura global del teclado pueden dar falsos positivos. Hay que firmar el binario.
- Whisper no es streaming: se transcribe al soltar el atajo.
