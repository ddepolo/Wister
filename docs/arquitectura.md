# Arquitectura

Cómo está armado Wister y por qué. Para compilar y medir, ver [`fase-0.md`](fase-0.md).

## Vista general

Wister es una app [Tauri 2](https://tauri.app): un proceso en Rust con dos ventanas web (WebView2). El trabajo pesado corre en hilos propios que se comunican por canales, y la interfaz se entera de todo por eventos de Tauri.

```
 ┌──────────────────────────────── Proceso wister-app (Rust) ─────────────────────────────────┐
 │                                                                                            │
 │  hilo wister-atajo              hilo wister-dictado                hilo wister-portapapeles│
 │  Raw Input ─▶ Detector ──────▶  (dueño del micrófono y del modelo) ───▶ portapapeles +     │
 │             (máquina de estados)  cpal ─▶ ring buffer ─▶ 16 kHz          Ctrl+V + restaurar │
 │                        Mensaje    has_voice ─▶ whisper.cpp ─▶ texto                        │
 │                                        │                                                   │
 │  comandos de la UI ──── Mensaje ──────▶│  (cambios de configuración, descargas, medidor)   │
 │                                        ▼                                                   │
 │                               eventos: estado, resultado, nivel                            │
 └────────────────────────────────────────┬───────────────────────────────────────────────────┘
                                          │ IPC de Tauri
                 ┌────────────────────────┴─────────────────────────┐
                 │ ventana "config": inicio, historial, diccionario,│
                 │   configuración y asistente                      │
                 │ ventana "overlay": pastilla con la onda, sin foco│
                 └──────────────────────────────────────────────────┘
```

## Estructura del repo

```
Cargo.toml                  workspace: versión, licencia y perfiles compartidos
crates/wister-core/         biblioteca sin Tauri, reutilizable
  src/audio.rs              captura (cpal + ring buffer), mono, remuestreo (rubato), WAV, has_voice
  src/models.rs             catálogo, descarga reanudable y verificación SHA-1
  src/stt.rs                motor whisper-rs y filtro de frases inventadas
  src/vad.rs                Silero VAD (modelo embebido en assets/)
crates/wister-cli/          bin `wister`: dictate, transcribe, bench, download...
src-tauri/                  la app
  src/main.rs               arranque, ventanas, plugins y comandos
  src/bandeja.rs            ícono de la bandeja y su menú (con los submenús de micrófono e idioma)
  src/volumen.rs            volumen y silencio del micrófono (IAudioEndpointVolume)
  src/hotkey.rs             Detector (máquina de estados del atajo) + Raw Input
  src/dictado.rs            hilo de dictado: modelo, grabación, transcripción, estado
  src/pegar.rs              portapapeles, Ctrl+V y restauración
  src/overlay.rs            mostrar/ocultar la pastilla sin activarla
  src/config.rs             config.json y los comandos de la ventana de configuración
  src/diccionario.rs        pista de vocabulario para Whisper y reemplazos de texto
  src/historial.rs          historial de dictados en SQLite y sus comandos
  src/sonidos.rs            tonos de inicio y fin generados en memoria
  src/registro.rs           logger del crate `log` que escribe wister.log
  src/sistema.rs            datos de la PC (Windows, CPU, RAM, placas de video)
  src/rendimiento.rs        prueba de rendimiento de los modelos
  src/diagnostico.rs        exportar el informe de diagnóstico
  tauri.conf.json           ventanas, bundle NSIS
src/                        interfaz en Svelte 5
  App.svelte                barra lateral y secciones (o el asistente)
  Inicio.svelte             estadísticas y últimos dictados
  Historial.svelte          buscador y lista del historial (también el resumen de Inicio)
  Diccionario.svelte        vocabulario y reemplazos
  Configuracion.svelte      modelo, micrófono, idioma, atajo, preferencias, historial y diagnóstico
  Rendimiento.svelte        la prueba de rendimiento
  Icono.svelte              íconos de la barra lateral
  estilos.css               colores (claro y oscuro) y estilos compartidos
  Asistente.svelte          asistente de primer uso
  CapturaAtajo.svelte       captura de un atajo nuevo
  Overlay.svelte            la pastilla con la onda
  tipos.ts                  tipos que reflejan los Serialize de Rust
scripts/                    dev.ps1, build.ps1, logo.py
```

## El dictado, paso a paso

1. **Apretar el atajo.** Raw Input entrega cada tecla al hilo `wister-atajo`, que alimenta al `Detector`. Cuando están todas las teclas del atajo abajo, emite `Inicio`.
2. **Grabar.** El hilo `wister-dictado` abre el micrófono al instante (tarda unos 20 ms), así que no se pierde el principio.
3. **Confirmar a los 300 ms.** El overlay, el estado "Grabando" y el sonido de inicio esperan a que el atajo lleve 300 ms apretado. Si antes se toca otra tecla, fue un atajo común (`Ctrl+Shift+T`) y no aparece nada.
4. **Soltar.** El `Detector` emite `Fin`, o `Cancelado` si se tocó otra tecla o fue un toque corto. Si se cancela, lo grabado se descarta.
5. **Filtrar.** Si el audio no tiene energía de voz (`Audio::has_voice`), no se sigue.
6. **Detectar la voz.** Se remuestrea a 16 kHz y Silero VAD deja solo los tramos con voz. Si no hay ninguno, no se transcribe.
7. **Transcribir.** whisper.cpp transcribe con el modelo que ya está en memoria. Si el resultado es solo una frase de las que Whisper inventa ("Gracias."), se descarta.
8. **Pegar.** El hilo `wister-portapapeles` guarda el portapapeles, pone el texto, manda `Ctrl+V` y a los 300 ms restaura lo que había.
9. **Informar.** El resultado va a la interfaz (evento `resultado`) y el estado vuelve a "En espera", lo que oculta el overlay.
10. **Anotar.** Si el historial está activado, el texto se guarda en SQLite con el título de la ventana que estaba activa al soltar el atajo. Va después de ocultar el overlay, para que la escritura no lo demore.

## Módulos

### Atajo (`hotkey.rs`)

`RegisterHotKey` (lo que usa `tauri-plugin-global-shortcut`) no alcanza: no avisa cuándo se **suelta** un atajo y no distingue izquierda de derecha. Se usa solo para reservar los atajos con tecla común (ver más abajo).

Wister escucha el teclado con **Raw Input** (`RegisterRawInputDevices` con `RIDEV_INPUTSINK` sobre una ventana oculta):

- **Por qué no un hook `WH_KEYBOARD_LL`**: fue la primera versión. Los hooks forman una cadena, y un programa con un hook más nuevo que no llama a `CallNextHookEx` deja a los demás sin teclas. En una PC de prueba, algún programa instalado se comía `Ctrl` y `Shift`, y el atajo dejaba de andar sin aviso. Raw Input recibe una copia de lo que llega al sistema y nadie puede interponerse.
- Raw Input informa `VK_SHIFT`/`VK_CONTROL` sin lado: el lado sale del scan code (Shift) o del prefijo E0 (Ctrl, Alt). Se descartan las teclas "falsas" que genera el teclado (VKey 0xFF, y los Shift con E0 que acompañan a las flechas con Bloq Num).
- Las teclas inyectadas con `SendInput`, como el propio `Ctrl+V` de Wister, llegan sin dispositivo (`hDevice` nulo) y se ignoran.
- Windows admite un registro de Raw Input por tipo de dispositivo y por proceso. El de Wister reemplaza el del teclado que hace tao (el runtime de Tauri), que solo sirve para eventos de dispositivo que no se usan.
- En los atajos de solo modificadores y teclas F, las teclas **no se tragan**: le siguen llegando a la app activa. Por eso tocar otra tecla con el atajo apretado cancela el dictado, y así los atajos comunes siguen funcionando.
- Atajos permitidos: `Ctrl`, `Shift` y `Alt` de cada lado, F1–F24, y `Ctrl` o `Alt` con **una** tecla común (letra, número o espacio). `Win` no, porque Raw Input solo observa y no puede impedir que abra el menú Inicio. `Ctrl+V` tampoco, porque Wister pega con esa combinación y se tragaría su propio pegado.
- **Atajos con tecla común**: se reservan con `RegisterHotKey` para que la app activa no reciba la tecla (si no, `Ctrl+Espacio` abriría el autocompletado de un editor). `RegisterHotKey` ata la combinación al hilo que la registra, así que `configurar` y `pausar` le piden la reserva al hilo `wister-atajo` con un mensaje (`WM_RESERVAR`) y esperan la respuesta: si otro programa ya usa la combinación, `guardar_config` devuelve el error y no guarda. Cuando la combinación coincide, Windows se traga la tecla común también para Raw Input (llega solo al soltarla), así que el `WM_HOTKEY` se toma como la tecla apretada. Mientras se captura un atajo nuevo, la reserva se suelta.
- **`Alt`**: apretar y soltar `Alt` sin otra tecla en el medio activa la barra de menú de la app. Al completarse un atajo con `Alt`, se inyecta la tecla sin asignar `0xE8` (el mismo truco que AutoHotkey); llega sin dispositivo y Wister la ignora.

El `Detector` es una máquina de estados sin nada de Win32 y con tests: `Reposo → Activo → (Fin | Cancelado)`, ignorando las repeticiones automáticas de las teclas.

**Manos libres** (`manos_libres` en la configuración): un toque corto, que si no sería `Cancelado { ToqueCorto }`, pasa a `ManosLibres` y emite el evento del mismo nombre; el hilo de dictado confirma la grabación en el acto, sin esperar el plazo de 300 ms. El próximo momento en que estén todas las teclas del atajo abajo emite `Fin` (al apretar, no al soltar) y espera a que se suelten. En ese estado las demás teclas no cancelan, salvo `Esc`: el usuario tiene las manos libres y puede estar usando el teclado. `hotkey::configurar` solo reinicia el detector si cambiaron las teclas o el modo, para que guardar otra opción no corte un dictado en curso.

**Atajo para traducir** (`atajo_traducir`, vacío si no hay): `Atajos` tiene dos `Detector` y les pasa cada tecla a los dos; cada evento sale con `Cual::Dictar` o `Cual::Traducir`. Si comparten teclas (`Ctrl+Shift` y `Ctrl+Shift+Alt`), al completar el más largo el más corto ve una tecla de más y se cancela; el `Cancelado` sale antes que el `Inicio` del otro, así que gana el que se completó. El hilo de dictado ignora los eventos del otro atajo mientras graba. No puede ser igual al principal (`atajo_traducir_valido`). La traducción es la de Whisper (`set_translate`), que solo va al inglés; los modelos turbo se entrenaron sin datos de traducción y escriben en el idioma original.

### Audio (`wister-core/src/audio.rs`)

- `cpal` abre el micrófono elegido, o el predeterminado, en su formato nativo (normalmente 48 kHz).
- El callback corre en el hilo de audio del sistema, que no puede reservar memoria ni bloquearse: solo mezcla a mono y escribe en un ring buffer sin locks (`ringbuf`, 2 s). Un hilo lo vacía cada 10 ms e informa el nivel RMS cada 50 ms para la onda del overlay.
- Al terminar se remuestrea a 16 kHz con `rubato` (FFT sincrónica).
- **Filtro de energía**: `has_voice` pide al menos 200 ms en ventanas de 20 ms con RMS mayor a 0,01. Un RMS global no sirve porque las pausas diluyen la voz. Es instantáneo y descarta el silencio total antes de gastar nada más.

### Detección de voz (`wister-core/src/vad.rs`)

Whisper **siempre** inventa algo con audio sin voz ("Gracias.", "¡Suscríbete!", restos de los subtítulos con los que se entrenó), y el filtro de energía deja pasar ruidos fuertes (tos, teclado, golpes). Por eso, antes de transcribir, pasa por **Silero VAD**:

- Se queda solo con los tramos con voz (con 100 ms de margen para no comerse sílabas) y los une con 100 ms de silencio. Menos audio para Whisper y menos texto inventado al final de la frase.
- Si no hay tramos con voz, no se transcribe.
- whisper.cpp puede aplicar el VAD dentro de `whisper_full`, pero whisper-rs usa `whisper_full_with_state`, que lo ignora. Por eso se usa la API independiente (`WhisperVadContext`).
- El modelo (`ggml-silero-v6.2.0.bin`, 865 KB, MIT) viaja dentro del binario con `include_bytes!` y se escribe en la carpeta de modelos la primera vez, porque whisper.cpp solo lo lee de un archivo. Así funciona desde el primer arranque y sin red.
- Corre en CPU con **un solo hilo**: para 10 s de audio tarda ~20 ms. Con 2 hilos tarda ~80 ms y con 4, ~180 ms, porque coordinarlos cuesta más de lo que ahorran.

Si al final el texto es solo una de las frases típicas (`stt::is_hallucination`), se descarta. Si aparece dentro de una frase real ("Gracias por la ayuda"), se deja.

### Transcripción (`wister-core/src/stt.rs`, `dictado.rs`)

- El modelo se carga una vez al arrancar, o al cambiarlo desde la configuración, y queda en memoria. Al cambiarlo se libera el anterior antes de cargar el nuevo, para no ocupar la memoria de la GPU dos veces.
- **Liberar el modelo** (`liberar_modelo_min`, 0 por defecto): el hilo de dictado espera mensajes con plazo (`recv_timeout`) hasta `ultimo_uso` + esos minutos y entonces lo suelta. Se vuelve a cargar al confirmarse la siguiente grabación: el micrófono sigue grabando en su hilo mientras tanto y el `Fin` queda en la cola. Un cambio de configuración no lo recarga si estaba liberado.
- **Modelo para traducir** (`modelo_traducir`, `None` = el mismo): `Dictado::traductor` se carga en `confirmar` la primera vez que se graba con el atajo de traducir, ya con la onda a la vista (el nivel del micrófono no pasa por el hilo de dictado, así que se sigue moviendo) y queda cargado. Si es igual al de dictar no se carga aparte; si cambia en la configuración, se suelta y el nuevo se carga al usarlo. Liberar la memoria y la prueba de rendimiento sueltan los dos. Si no se puede cargar, se traduce con el de dictar.
- **Calentamiento**: la primera transcripción con Vulkan compila shaders (unos 7 s la primera vez; después el driver los cachea). Al cargar el modelo se transcribe 1 s de silencio para que no lo pague el primer dictado. Se hace dos veces: la segunda mide cuánto cuesta un trabajo corto ya compilado.
- **Despertar la GPU**: después de ~30 s quieta, una RTX 5070 Ti tardaba 2 a 3 veces más (60 ms → 180–270 ms; medido con `wister bench --pausa 30`). Al confirmarse la grabación (300 ms), si Whisper estuvo 5 s o más sin usarse, se transcribe 1 s de silencio mientras el usuario habla; con eso la medición vuelve a ~55–80 ms (`--despertar`). Solo si el calentamiento medido fue de menos de 300 ms: en una GPU integrada lenta ese trabajo tarda más de un segundo y demoraría un dictado corto.
- **Ventana de 30 s completa**: Whisper codifica siempre 30 s aunque el dictado dure 3. Se probó achicarla al largo del audio (`audio_ctx`): fue 2,4–3,2 veces más rápido en CPU, pero con `large-v3-turbo` escribió texto sin sentido (hasta en chino) y en la GPU obligó a compilar shaders para cada tamaño. Se descartó.
- Sampling greedy (`best_of: 1`): para dictado alcanza y es bastante más rápido que beam search.
- Con menos de 1 s de audio Whisper tiende a inventar, así que se completa con silencio hasta 1 s.
- Backends: CPU (con AVX2), **Vulkan** (NVIDIA, AMD, Intel) y CUDA como opción de compilación. Vulkan es el de por defecto porque las DLL de CUDA pesan cientos de MB.
- El modelo recomendado es `large-v3-turbo-q5_0` si se usa la GPU y `small` si no. Con Vulkan, "hay GPU" quiere decir que el binario tiene Vulkan, que Vulkan arrancó (`ggml_backend_reg_by_name("Vulkan")`) **y** que `whisper_rs::vulkan::list_devices()` encuentra algún dispositivo (se consulta una vez: inicializar Vulkan tarda). Sin dispositivo, whisper.cpp sigue en CPU sin avisar. Una GPU integrada cuenta como GPU; la prueba de rendimiento dice si en esa PC conviene, y "Usar la placa de video" en Configuración permite pasar a la CPU.

### Un solo instalador para GPU y CPU (`gpu.rs`)

- `vulkan-1.dll` viene con los drivers de video. Importada de forma normal, en una PC sin drivers (o en una máquina virtual) Windows no abre el programa. Por eso se carga de forma diferida (`/DELAYLOAD:vulkan-1.dll` + `delayimp.lib`, en `src-tauri/build.rs`): recién cuando whisper.cpp la usa.
- whisper.cpp registra el backend de Vulkan la primera vez que se usa ggml, aunque sea para la CPU, y para eso llama a `vkGetInstanceProcAddr`. Si la DLL no está, el hook de fallas de MSVC (`__pfnDliFailureHook2`) devuelve una `vkGetInstanceProcAddr` de mentira cuyas funciones devuelven `VK_ERROR_INITIALIZATION_FAILED`. La primera (`vkEnumerateInstanceVersion`) hace que vulkan.hpp tire una excepción que `ggml_backend_vk_reg` ataja, y whisper.cpp sigue solo con la CPU.
- Listar las GPU (`ggml_backend_vk_get_device_count`) no ataja esa excepción y aborta el programa. Por eso `stt::gpu_devices` primero se fija que el backend de Vulkan haya quedado registrado.
- **"Usar la placa de video"** (`Config::usar_gpu`) se aplica al momento si Vulkan se cargó al arrancar. Si al arrancar estaba apagada, Vulkan no se carga (el hook de aviso, `__pfnDliNotifyHook2`, hace lo mismo que si faltara la DLL), así que para volver a usar la GPU hay que reiniciar; la UI ofrece hacerlo.
- **Drivers que cierran la app**: mientras arranca Vulkan y se carga el primer modelo (y cada vez que se carga uno en la GPU) existe el archivo `usando-gpu` en la carpeta de la configuración. Si al arrancar sigue ahí, la sesión anterior se cerró de golpe: se apaga `usar_gpu`, no se carga Vulkan y Configuración lo avisa. Lo decide un plugin de Tauri (`gpu::plugin`) porque los plugins se inician antes de crear las ventanas, que llaman comandos que tocan Vulkan, y después del de instancia única, para que una segunda instancia no toque la marca.
- Para probarlo en una PC con drivers: con "Usar la placa de video" apagada, `vulkan-1.dll` no aparece entre los módulos del proceso y el registro dice `backends = 1`. El caso de la DLL que falta se prueba con el instalador en el Sandbox de Windows.

### Pegado (`pegar.rs`)

1. Esperar (hasta 1,5 s) a que no quede ningún modificador apretado, para que el `Ctrl+V` no salga como `Ctrl+Shift+V`.
2. Si la ventana activa corre como administrador, no pegar: por UIPI Windows descarta el `SendInput` sin avisar. El texto queda en el portapapeles y la interfaz lo informa.
3. Guardar todos los formatos del portapapeles que sean memoria global (texto, imágenes DIB, HTML…). Los objetos GDI y privados se saltean: Windows sintetiza `CF_BITMAP` a partir de `CF_DIB`.
4. Poner el texto marcado con `ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory = 0` y `CanUploadToCloudClipboard = 0`, para que no aparezca en `Win+V` ni se sincronice.
5. `SendInput`: `Ctrl` abajo, `V` abajo, `V` arriba, `Ctrl` arriba. Según `metodo_pegado` puede ser `Shift+Insert` (con `KEYEVENTF_EXTENDEDKEY`, para que sea el Insert de las flechas y no el 0 del teclado numérico) o `Ctrl+Shift+V`. Con `enviar_enter`, 100 ms después va un `Enter`: algunas apps (Electron) insertan lo pegado un instante más tarde. "Solo copiar" deja el texto en el portapapeles, no restaura nada y avisa en el overlay.
6. A los 300 ms, restaurar lo guardado (con las mismas marcas), **solo si** nadie cambió el portapapeles mientras tanto (`GetClipboardSequenceNumber`). La app destino lee el portapapeles cuando procesa el `Ctrl+V`, no cuando lo recibe.

El portapapeles lo maneja un hilo propio con una ventana `HWND_MESSAGE` que procesa mensajes cada 10 ms. Windows le manda mensajes **sincrónicos** al dueño del portapapeles (por ejemplo, `WM_DESTROYCLIPBOARD` cuando otra app lo vacía), y si ese hilo no los atiende, la otra app se cuelga esperando.

Si un dictado va a la misma ventana que el anterior antes de 60 s, se le antepone un espacio (salvo que empiece con puntuación). Con `espacio_final` el espacio va siempre al final y no se antepone. Saber qué hay antes del cursor requeriría UI Automation.

### Overlay (`overlay.rs`, `Overlay.svelte`)

- Ventana transparente, sin bordes, siempre visible, que deja pasar los clics.
- **Nunca puede quedarse con el foco**, porque el `Ctrl+V` iría a parar al overlay. Lleva `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` y se muestra y oculta con `ShowWindow` nativo (`SW_SHOWNOACTIVATE` / `SW_HIDE`). El `show()` de Tauri activa la ventana, y como Tauri no se entera de que se mostró por fuera, su `hide()` no hace nada.
- Se ubica al centro del área de trabajo del monitor donde está el mouse, abajo o arriba según `posicion_overlay`.
- Con el atajo de traducir, el estado es `Grabando { traducir: true }` y la pastilla muestra "EN".

### Configuración (`config.rs`)

- `config.json` en `%APPDATA%\ar.wister.app\`. Se guarda en cada cambio, y el hilo de dictado recibe la configuración nueva por su canal.
- Los campos que faltan toman su valor por defecto (`#[serde(default)]`), así una configuración vieja sigue sirviendo. Un modelo o atajo que ya no es válido vuelve al de por defecto.
- Tauri crea las ventanas de `tauri.conf.json` **antes** del `setup`, y en release la interfaz embebida carga tan rápido que llama a los comandos antes de que el `setup` registre su estado. Por eso los comandos usan `try_state` para lo que se registra en el `setup`.
- **Instancia única** (`tauri-plugin-single-instance`): abrir Wister de nuevo muestra la ventana de la instancia que ya corre, en vez de sumar otra que escucharía el atajo y pegaría cada dictado dos veces.

### Historial (`historial.rs`, `Historial.svelte`)

- SQLite embebido (`rusqlite` con `bundled`: no depende de un SQLite instalado) en `%APPDATA%\ar.wister.app\historial.db`. Tabla `dictados`: fecha (ms UTC), texto, duración del audio, palabras y título de la ventana destino.
- El esquema se versiona con `PRAGMA user_version`: `MIGRACIONES` es una lista y al abrir se aplican las que faltan.
- La conexión se abre la primera vez que se usa; el estado se registra antes del `setup`, así que los comandos usan `State`.
- `secure_delete` para que lo borrado no quede en el archivo, y "Borrar todo" hace `VACUUM`. WAL con `synchronous = NORMAL`: cada dictado no espera al disco (un corte de luz puede perder el último, pero no corrompe la base).
- La búsqueda usa una función SQL propia, `plegar` (minúsculas y sin tildes; la `ñ` se deja), con `instr` en vez de `LIKE` para no tener que escapar `%` y `_`.
- La interfaz se actualiza con el evento `historial` (`agregado`, `borrado`, `borrado_todo`, `error`) sin volver a pedir la lista.
- **Estadísticas** (comando `estadisticas`): una consulta agrupa los dictados por día del calendario local (`date(..., 'localtime')`) y cuenta cuántos días atrás es cada uno; el resto se calcula en Rust (`resumir`, con tests). El tiempo ahorrado es lo que se tardaría tipeando a 40 palabras por minuto menos lo que duró el audio. La racha cuenta días seguidos hasta hoy o hasta ayer, para que no se corte antes del primer dictado del día.

### Diccionario (`diccionario.rs`, `Diccionario.svelte`)

- Se guarda en `config.json`: `vocabulario` (lista de palabras) y `reemplazos` (pares `buscar`/`reemplazar`, en orden).
- **Vocabulario**: las palabras, sin repetidas, se juntan con comas ("Wister, Tauri, Svelte.") y van como `initial_prompt` en cada dictado. Tope de 600 caracteres: Whisper usa como mucho la mitad de su contexto de texto y descarta el principio. La pista inclina a Whisper, pero no le gana a una forma común del idioma: "de Marco" le gana a "Demarco" aunque "Demarco" esté en el vocabulario. Para eso están los reemplazos. Si Whisper devuelve la pista misma (pasa con audio casi vacío), se descarta como las frases fantasma.
- **Reemplazos**: se aplican en orden sobre el texto transcripto, antes de pegar y de guardarlo en el historial. Se buscan palabras o frases completas, carácter por carácter y sin distinguir mayúsculas (el borde solo se exige si la búsqueda empieza o termina con letra o número). `\n` en el reemplazo es un salto de línea: se sacan el espacio de antes y la puntuación que Whisper pone después ("Hola. Punto y aparte. Chau." → "Hola.\nChau."). Un reemplazo vacío borra la frase y la coma repetida. Si todo el texto se borra, el dictado se descarta. Las comparaciones no distinguen tildes (`plegar`), salvo la ñ.
- Los signos dictados (`COMANDOS`: "dos puntos", "abrir paréntesis"...) se pegan a las palabras. Whisper toma cada comando como el fin de una oración y le pone un punto, así que antes del signo se sacan los puntos y comas, y también después de uno que abre; después de uno que cierra quedan, porque son de la oración: "Abrir paréntesis. Hola. Cerrar paréntesis." → "(Hola).".
- "No poner punto al final" (`sin_punto_final`) se aplica después de los reemplazos y deja los puntos suspensivos y los signos de pregunta y exclamación.

### Volumen del micrófono (`volumen.rs`)

- `IAudioEndpointVolume` (crate `windows` 0.62, el mismo que ya trae Tauri; `windows-sys` no tiene las interfaces COM). Es el volumen de entrada de Windows: cambia para todas las apps, y así se le dice al usuario.
- El dispositivo se busca por el nombre de `PKEY_Device_FriendlyName`, que es el mismo que usa cpal, con el mismo criterio que al grabar (exacto, o por subcadena sin distinguir mayúsculas). Si no está, se usa el predeterminado (`eCapture`, `eConsole`), igual que el dictado.
- Cada llamada corre en un hilo propio con COM multihilo: el hilo de la ventana ya lo tiene inicializado de otra forma.
- La interfaz manda un cambio por vez mientras se arrastra el control, y el último al terminar. El medidor de nivel usa `probar_microfono` y se apaga al salir de la sección o al perder el foco, para no dejar el micrófono abierto.

### Diagnóstico (`registro.rs`, `sistema.rs`, `rendimiento.rs`, `diagnostico.rs`)

- **Registro**: un logger propio del crate `log` escribe en `%LOCALAPPDATA%\ar.wister.app\logs\wister.log` (en desarrollo, también por la consola). Al arrancar, si pasa de 2 MB se renombra a `wister.anterior.log`. Nunca se anota el texto dictado: de cada dictado quedan la duración, las palabras, los tiempos y el resultado del pegado. Un `panic` también queda anotado.
- whisper.cpp y ggml llegan por el mismo camino (feature `log_backend` de whisper-rs). Se anotan sus advertencias y errores. Los mensajes informativos solo se anotan mientras se carga un modelo (`con_detalle_nativo`), y de esos, solo los que dicen si usa GPU, qué backend y cuánta memoria: el VAD escribe varias líneas en cada dictado y los hiperparámetros del modelo no aportan.
- **Sistema**: versión de Windows, CPU y placas de video salen del registro de Windows (`ProductName` dice "Windows 10" también en Windows 11: se corrige por el número de build); la RAM, de `GlobalMemoryStatusEx`. Se anota una línea al arrancar el hilo de dictado, no en el `setup`, porque listar las GPU inicializa Vulkan.
- **Prueba de rendimiento**: el hilo de dictado graba la frase con el micrófono de la configuración (el nivel va al medidor por `nivel_prueba`), la recorta con el VAD y, con el atajo en pausa y el modelo actual liberado, carga cada modelo descargado con GPU y con CPU, lo calienta y transcribe la frase. Los aciertos son 100 menos la tasa de error por palabra (distancia de edición, sin mayúsculas ni puntuación); la frase no tiene números porque Whisper puede escribirlos con cifras. Se recomienda el modelo de mejor calidad que transcribe en 1 s o menos con el backend que usa la app. El avance llega por el evento `rendimiento`. Si se aprieta el atajo mientras se graba la frase, la prueba se cancela.
- **Informe**: `exportar_diagnostico` arma un texto con el sistema, el estado, la configuración, los modelos, los micrófonos y las últimas 3000 líneas del registro, lo guarda en Descargas y lo muestra en el Explorador (`explorer /select,` con `raw_arg`, porque no entiende las comillas que `arg` pondría alrededor de todo).

### Ventana principal (`App.svelte`)

- Barra lateral con Inicio, Historial, Diccionario y Configuración, el estado del dictado y "Salir de Wister" (con confirmación: cerrar la ventana solo la esconde en la bandeja).
- Las secciones quedan montadas y se ocultan con `hidden`: así no se pierden la búsqueda del historial ni el progreso de una descarga al cambiar de sección.
- "Copiar el último dictado" copia al portapapeles y avisa en el overlay (`overlay::avisar`). Pegarlo directamente no es confiable: al abrir el menú el foco pasa a la barra de tareas y Windows no deja devolvérselo a otra app.
- Bandeja (`bandeja.rs`): doble clic abre la ventana; el menú (Abrir Wister, Copiar el último dictado, Micrófono, Idioma, Salir) va solo en el clic derecho, porque con el izquierdo el primer clic abriría el menú y el doble clic no llegaría. El submenú Micrófono se rearma cuando el mouse entra al ícono (`TrayIconEvent::Enter`, antes de que se pueda abrir el menú) y cada vez que se guarda la configuración. Los ids de los ítems son `mic:<nombre>` e `idioma:<código>` (la lista de idiomas repite la de `src/tipos.ts`); en el texto, `&` se duplica porque Windows lo toma como tecla de acceso.
- `guardar_config` emite el evento `config`: así la ventana se entera de un micrófono o un idioma elegido desde la bandeja.
- El logo se importa con `?no-inline`: si Vite lo embebiera como `data:`, la CSP no lo dejaría cargar.

### Modelos (`wister-core/src/models.rs`)

- Catálogo embebido con nombre, tamaño y el SHA-1 que publica whisper.cpp en su `models/README.md`.
- Cada modelo tiene una estimación de la memoria que ocupa cargado (`memory_mb`). Si pasa de un cuarto de la RAM, la UI avisa antes de descargarlo y el recomendado baja al mejor que entre. Para probarlo en una PC con mucha RAM, `WISTER_RAM_MB` simula otra cantidad.
- Descarga reanudable (`.part` + header `Range`) desde Hugging Face, sin timeout, y verificación del hash al terminar.
- `tiny` no está: en español transcribe demasiado mal.
- **Modelos propios**: `models::custom` lista los `.bin` de la carpeta que no son del catálogo; en la configuración se guardan por nombre de archivo (`is_custom`: terminan en `.bin`) y `path_of` no acepta rutas que salgan de la carpeta. Solo cuentan los que tienen la cabecera de Whisper (`is_whisper_file`): la marca `ggml` y un vocabulario de 51.000 a 52.000. En la misma carpeta está el VAD (`ggml-silero-v6.2.0.bin`, también ggml) y whisper.cpp aborta el proceso si se lo carga como Whisper. No se verifican con hash ni entran en la prueba de rendimiento.
- Junto con las actualizaciones (`actualizar.rs`), es el único código que usa la red.

## Compilación en Windows

Dos trampas que resuelven `scripts/dev.ps1` y `scripts/build.ps1`:

- **whisper.cpp sin `/O2`**: el crate `cmake` reemplaza `CMAKE_C_FLAGS_RELEASE` por los flags de `cc`, que en MSVC no traen `/O2`, y whisper.cpp queda sin optimizar: unas 8 veces más lento en CPU. Se arregla definiendo `CMAKE_C_FLAGS_RELEASE` y `CMAKE_CXX_FLAGS_RELEASE` como `/MD /O2 /Ob2 /DNDEBUG`, que whisper-rs-sys le pasa a CMake. Después de cambiarlas hay que correr `cargo clean -p whisper-rs-sys`.
- **Rutas largas con Vulkan**: el subproyecto `vulkan-shaders-gen` queda tan anidado dentro de `target\` que MSBuild supera los 260 caracteres (`FTK1011`, `MSB8066`). Se compila en `C:\wt` (desarrollo) y `C:\wr` (release).
- **Instrucciones de CPU**: `build.ps1` compila con `GGML_NATIVE=OFF` y AVX2, también con Vulkan (sin GPU se usa el procesador). `dev.ps1` usa las nativas, y por eso cada uno tiene su target: whisper.cpp no se recompila solo si cambian esas variables.

## Publicar una versión

1. Subir la versión en `Cargo.toml` y `package.json`, y pasar lo de "Sin publicar" del `CHANGELOG.md` a su sección.
2. `.\scripts\release.ps1`: compila el instalador y deja en `publicar\v<versión>\` (dentro del proyecto, ignorada por git) el `.exe`, `latest.json`, `notas.md` y `SHA256SUMS.txt`. Sirve para probar el instalador antes de publicar.
3. Tag `v<versión>` y push. El workflow `release.yml` corre el mismo `release.ps1` en GitHub Actions y deja un **borrador** de release con esos archivos (pre-release si la versión tiene sufijo); se revisa y se publica desde GitHub. Si el tag no coincide con la versión de `Cargo.toml`, falla.

El workflow necesita el secret `TAURI_SIGNING_PRIVATE_KEY` con el contenido de la clave de las actualizaciones. También se puede correr a mano (Actions → Release → Run workflow): compila y sube los archivos como artefacto, sin crear nada. Hasta la 0.5.0 se publicaba con `gh release create` desde la PC, con lo que compilaba `release.ps1`.

**Firma con SignPath (pendiente)**: la firma de Authenticode tiene que ir **antes** de la del actualizador, porque la de minisign cubre los bytes exactos del `.exe` y firmarlo después la invalidaría. Hay que firmar `wister-app.exe` antes de que NSIS lo empaquete, y el instalador antes de generar su `.sig`. Tauri tiene `bundle.windows.signCommand` para eso; falta ver cómo combinarlo con SignPath cuando aprueben la postulación.

**Betas**: versión con sufijo (`0.5.0-beta.1`) y `release.ps1 -Beta`, que toma las notas de "Sin publicar" y muestra el comando con `--prerelease`. GitHub no cuenta una pre-release como "latest", así que el actualizador no se la ofrece a nadie: se instala a mano. Quien la instala recibe después la versión final, que es mayor (`0.5.0` > `0.5.0-beta.1`). El script no deja publicar una versión con sufijo sin `-Beta` ni al revés.

### Actualizaciones (`actualizar.rs`)

- `tauri-plugin-updater`. El botón de Configuración llama a `buscar_actualizacion` y a `instalar_actualizacion`. El endpoint es `releases/latest/download/latest.json`, así que siempre apunta al último release que no sea pre-release.
- **Búsqueda automática** (`Config::buscar_actualizaciones`, prendida por defecto): un hilo busca al minuto de arrancar (para no competir con la carga del modelo) y después cada 24 h, contadas con la hora del sistema y revisadas cada hora para que una suspensión no las corra. Si hay versión nueva la guarda (`Pendiente`, comando `actualizacion_pendiente`) y emite `actualizacion_disponible`; Inicio muestra el cartel (`AvisoActualizacion.svelte`) y Configuración la muestra en "Acerca de". "Ahora no" guarda esa versión en `localStorage` y el cartel vuelve recién con la siguiente. Sin conexión no se avisa nada (queda en el registro). Instalar siempre lo decide el usuario.
- Hasta la 0.3.0 había dos instaladores, y cada uno busca su entrada en `latest.json`: `windows-x86_64` (Vulkan) y `windows-x86_64-cpu` (`UpdaterBuilder::target`). Desde la 0.4.0 hay uno solo y las dos entradas apuntan a él, así que las instalaciones de solo CPU se pasan solas. La build de solo CPU (`build.ps1 -Cpu`) queda para probar y sigue buscando la entrada `-cpu`.
- Los instaladores se firman con una clave de Tauri (minisign), distinta de la firma de código de Windows: la privada está en `%USERPROFILE%\.tauri\wister-actualizaciones.key`, fuera del repo, y la pública en `tauri.conf.json`. **Si se pierde, las versiones instaladas no pueden verificar las nuevas.** `requireSignedVersion` exige que la firma incluya la versión, para que no se pueda forzar la vuelta a una versión vieja.
- Para probar sin publicar: `release.ps1 -Prueba` compila apuntando a `http://127.0.0.1:8765` (`scripts/actualizacion-prueba.json`). Se instala esa versión, se sube el número, se vuelve a correr y se sirve la carpeta con `python -m http.server 8765`.

En desarrollo, las dependencias y `wister-core` se compilan optimizadas (`[profile.dev.package]` en el `Cargo.toml`): los genéricos de rubato se instancian en `wister-core`, y sin optimizar el remuestreo de 12 s de audio tardaba 289 ms (optimizado, 5 ms).

## Rendimiento

Medido en un Intel Core Ultra 7 265K con una RTX 5070 Ti (detalle en [`fase-0.md`](fase-0.md)):

| | 10 s de audio (bench) | En la app, al soltar el atajo |
|---|---:|---:|
| `large-v3-turbo-q5_0`, GPU (Vulkan) | ~80 ms | ~150–350 ms |
| `small`, CPU (8–16 hilos) | ~1,2–1,6 s | — |

La diferencia entre el bench y la app todavía no está explicada. Puede ser que la GPU baje los relojes en reposo entre dictados: en la prueba de rendimiento, con la GPU recién usada, la app transcribe 10 s en ~110 ms, pero un dictado de 1,6 s media hora después de cargar el modelo tardó 280 ms. El registro permite juntar más casos.

## Privacidad

- Sin telemetría ni reportes automáticos de errores. El registro de funcionamiento queda en la PC y sale solo si el usuario exporta el diagnóstico y lo comparte; no incluye el texto dictado.
- El audio se procesa en memoria y no se guarda.
- El historial guarda solo el texto, en la PC, y se puede desactivar o borrar.
- La red se usa para bajar modelos, a pedido, y para pedir `latest.json` a GitHub si la búsqueda automática de actualizaciones está prendida. No se manda ningún dato del usuario.

## Riesgos y preguntas abiertas

- **Antivirus**: `SendInput` y la lectura global del teclado pueden disparar falsos positivos. La mitigación es firmar el binario (hay firma gratuita para proyectos open source, como SignPath) y publicar el código.
- **Detección de GPU**: con Vulkan se detecta si hay un dispositivo, pero una GPU integrada débil cuenta igual y puede ser más lenta que la CPU. La prueba de rendimiento lo muestra, y "Usar la placa de video" permite pasar a la CPU.
- **Streaming**: Whisper no transcribe en vivo. Hoy se transcribe todo al soltar el atajo.
