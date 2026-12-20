# Inventario F2 — Acciones del escritorio de la pill (`atic` 0.9.5, rama `dev`)

Informe de solo lectura para la fase **F2** de [PLAN_ATIC_CONECTADO.md](../docs/PLAN_ATIC_CONECTADO.md). Todas las rutas son relativas a `/Users/chrstsg/dev/gpui03/atic` y verificadas contra el código actual sin editar archivos.

> **Nota sobre seguridad y contrato:** Todas las llamadas `run(input, quién)` ocurren fuera del hilo de UI de GPUI. Las acciones que inyectan mouse o teclado ([platform/control.rs:49](../apps/atic/src/platform/control.rs#L49)) **no deben publicarse a agentes** (regla explícita en [PLAN_ATIC_CONECTADO.md:140](../docs/PLAN_ATIC_CONECTADO.md#L140)). La decisión D4 expone todas las acciones a agentes externos con el token de `hub.json`, así que la clasificación `read` vs `sensitive` pesa más en datos privados o con efectos fuera del equipo.

---

## 1. Clipboard

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `clipboard_owner::owns()` | [clipboard_owner.rs:53](../apps/atic/src/clipboard_owner.rs#L53) | **Sí** (`OnceLock` + `AtomicBool`) | `false` si `native_pill` está apagado o en dev (`dev::on()`). |
| `clipboard_owner::with_history(f)` | [clipboard_owner.rs:77](../apps/atic/src/clipboard_owner.rs#L77) | **Sí** (`Arc<Mutex<History>>`) | Da acceso al historial compartido en memoria y su carpeta; devuelve `None` si la pill no es dueña. |
| `clipboard_owner::set_pinned(id, pinned)` | [clipboard_owner.rs:59](../apps/atic/src/clipboard_owner.rs#L59) | **Sí** (`Mutex`) | Fija/suelta en `history.json`. |
| `clipboard_owner::delete(id)` | [clipboard_owner.rs:68](../apps/atic/src/clipboard_owner.rs#L68) | **Sí** (`Mutex`) | Borra de `history.json` y evita re-captura (`deleted_fingerprints`). |
| `History::recent(limit)` | [crates/clipboard/src/store.rs:170](../crates/clipboard/src/store.rs#L170) | **Sí** (dentro de `with_history`) | Textos e imágenes, fijados primero y luego más recientes. |
| `History::import_text(...)` | [crates/clipboard/src/store.rs:186](../crates/clipboard/src/store.rs#L186) | **Sí** (dentro de `with_history`) | Inserta texto en el historial sin tocar necesariamente el SO. |
| `history::dir()` / `history::load_if_changed(dir, seen)` | [history.rs:62](../apps/atic/src/history.rs#L62), [history.rs:80](../apps/atic/src/history.rs#L80) | **Sí** (disco) | Lectura directa de `history.json` incluso cuando `owns() == false`; **pero** `entry()` dispara `ocr_index::request()` y `app_icon::icon_for()` y `ensure_thumbnail()`. Conviene usar `atic_clipboard::load_history(&dir)` ([crates/clipboard/src/lib.rs:32](../crates/clipboard/src/lib.rs#L32)) para no generar trabajo gráfico ni mutar `ocr_index` desde una acción. |
| `ocr_index::text(key)` / `key(...)` | [clipboard/ocr_index.rs:109](../apps/atic/src/clipboard/ocr_index.rs#L109), [clipboard/ocr_index.rs:118](../apps/atic/src/clipboard/ocr_index.rs#L118) | **Sí** (`OnceLock<Mutex<State>>`) | Devuelve texto OCR ya indexado de una imagen del historial (`clipboard-ocr.json`). |
| `atic_clipboard::set_system_text(text)` / `try_clipboard_read` | [crates/clipboard/src/lib.rs:25](../crates/clipboard/src/lib.rs#L25) | **Sí** (candado interno) | Lee/escribe el portapapeles del SO; en macOS conviene envolver con `platform::pooled`. |
| `atic_clipboard::clipboard_is_sensitive()` | [crates/clipboard/src/sensitive.rs:15](../crates/clipboard/src/sensitive.rs#L15), [sensitive.rs:67](../crates/clipboard/src/sensitive.rs#L67) | **Sí** | Windows (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`) y macOS (`ConcealedType`, `TransientType`). |
| `secrets::mask(text)` | [secrets.rs:26](../apps/atic/src/secrets.rs#L26) | **Sí** (pura) | Enmascara tokens (`sk-`, `ghp_`, `AKIA`, `password=`, llaves privadas) para evitar filtrar secretos en respuestas. |
| `clipboard::fold` / `matches_query` | [clipboard.rs:2015](../apps/atic/src/clipboard.rs#L2015), [clipboard.rs:2020](../apps/atic/src/clipboard.rs#L2020) | **Sí** (pura) | Búsqueda normalizada sin tildes. |
| `clip_image::write` / `write_files` / `read_files` | [clip_image.rs:19](../apps/atic/src/clip_image.rs#L19), [clip_image_macos.rs:11](../apps/atic/src/clip_image_macos.rs#L11) | Parcial | **Ojo:** `clip_image_macos.rs` llama a `NSPasteboard::generalPasteboard()` directamente; usarlo fuera del hilo principal en macOS conviene pasarlo por `autoreleasepool` o `main_thread::sync`. |
| `paste_queue::enqueue(text)` | [paste_queue.rs:38](../apps/atic/src/paste_queue.rs#L38) | **Sí** (`Mutex`) | **No exponer a agentes**: dispara `paste::send_paste_chord` (Cmd/Ctrl+V sintético al frente). |

### Acciones propuestas
| id | Qué hace | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `clipboard.recent` | Lista los últimos ítems (texto, color, imagen + texto OCR si existe). | `{ limit?: number (default 20, max 100), kind?: "all"\|"text"\|"image", include_raw?: bool }` | `{ items: [{ id, kind, preview, text?, image_path?, ocr_text?, pinned, created_at_ms, source, source_app?, masked }] }` | **`read`** si devuelve `preview`/texto pasado por `secrets::mask` (coincide con [PLAN_ATIC_CONECTADO.md:135](../docs/PLAN_ATIC_CONECTADO.md#L135)). **`sensitive`** si `include_raw: true` o se entrega sin enmascarar (los agentes externos ven todo por D4 y el usuario copia claves a mano fuera de gestores). | **S** |
| `clipboard.search` | Busca por texto y por OCR de imágenes en el historial. | `{ query: string, limit?: number (default 20) }` | Igual que `clipboard.recent` | **`read`** (enmascarado con `secrets::mask`) / **`sensitive`** si devuelve contenido crudo. | **S** |
| `clipboard.copy` | Copia un texto (o el contenido de un ítem por `id`) al portapapeles del sistema. | `{ text?: string, id?: string }` (uno de los dos) | `{ ok: true, kind }` | **`act`** (reemplaza el portapapeles actual del usuario; no mueve mouse/teclado). | **S** |
| `clipboard.pin` | Fija o desfija un ítem del historial. | `{ id: string, pinned: bool }` | `{ id, pinned }` | **`act`**. | **S** |
| `clipboard.delete` | Elimina un ítem del historial (`history.json`). | `{ id: string }` | `{ id, deleted: bool }` | **`act`** (destructivo pero local y acotado a un ítem). | **S** |
| `clipboard.read_current` | Lee el contenido actual del portapapeles del SO (respeta `clipboard_is_sensitive()`). | `{}` | `{ kind, text?, image_size?, sensitive }` | **`sensitive`** (puede contener algo recién copiado que aún no pasó por el watcher ni se filtró; si `clipboard_is_sensitive()` es `true`, devolver error `unavailable` o `{ sensitive: true }` sin el texto). | **S** |

### Trampas
- **Privacidad:** `clipboard_is_sensitive()` protege lo que marcan gestores de contraseñas, pero no lo copiado a mano; `secrets::mask()` debe aplicarse por defecto en lecturas. Si se ofrece texto crudo, separar acción o exigir `sensitive`.
- **Propiedad del archivo:** en modo dev (`dev::on()`) o sin `native_pill`, `clipboard_owner::owns()` es `false`: `pin`/`delete` no funcionarán (devolver `unavailable` con motivo claro). Para lectura sí se puede leer `history.json` desde disco.
- **No depender de `ClipboardPanel`:** `ClipboardPanel::recent()` ([clipboard.rs:789](../apps/atic/src/clipboard.rs#L789)) vive en la UI; no la necesitas si lees de `clipboard_owner::with_history` / `atic_clipboard::load_history`.

---

## 2. Textos / tareas / notas / prompts

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `Tasks::load()` / `ordered()` / `pending()` / `today()` | [tasks.rs:52](../apps/atic/src/tasks.rs#L52), [131](../apps/atic/src/tasks.rs#L131), [142](../apps/atic/src/tasks.rs#L142), [147](../apps/atic/src/tasks.rs#L147) | **Sí** (disco, `write_atomic`) | `update()` recarga de disco antes de guardar, así no pisa cambios concurrentes de Reuniones. |
| `Tasks::add(text)` / `toggle(id)` / `remove(id)` / `clear_done()` | [tasks.rs:109](../apps/atic/src/tasks.rs#L109)–[140](../apps/atic/src/tasks.rs#L140) | **Sí** (disco) | Falta un `Mutex` en proceso si dos acciones HTTP escriben a la vez en `tasks.json` (carrera de lectura-escritura). |
| `Tasks::import(...)` / `import_summary(...)` / `import_meetings(...)` | [tasks.rs:161](../apps/atic/src/tasks.rs#L161), [201](../apps/atic/src/tasks.rs#L201), [209](../apps/atic/src/tasks.rs#L209) | **Sí** | Extrae tareas pendientes de resúmenes de Reuniones sin duplicar las borradas. |
| `snippets::expand(body, clipboard)` | [snippets.rs:220](../apps/atic/src/snippets.rs#L220) | **Sí** (pura) | Expande `{fecha}`, `{hora}`, `{portapapeles}`, etc. |
| `load_pad()` / `save_pad(body)` | [snippets.rs:288](../apps/atic/src/snippets.rs#L288), [296](../apps/atic/src/snippets.rs#L296) | **Sí** (disco; **hoy privadas**) | Solo necesitan hacerse `pub(crate)`. Escriben `scratchpad.json` compartido con Tauri. |
| `load_atic()` / `Local::load()` / `Local::save()` | [snippets.rs:241](../apps/atic/src/snippets.rs#L241), [248](../apps/atic/src/snippets.rs#L248), [401](../apps/atic/src/snippets.rs#L401) | **Sí** (disco; **hoy privadas**) | Atic nunca escribe `snippets.json`, solo `snippets-local.json`. |
| `prompts::saved(kind)` / `get(id)` / `add(...)` / `update(...)` / `remove(id)` / `active_dictation()` / `set_active_dictation(id)` | [prompts.rs:99](../apps/atic/src/prompts.rs#L99)–[157](../apps/atic/src/prompts.rs#L157) | **Sí** (disco) | **Ojo:** `store()` usa `std::fs::write` (no atómico) y sin `Mutex`. |
| `text_window::translate::resolve()` | [text_window/translate.rs:144](../apps/atic/src/text_window/translate.rs#L144) | **Sí** (bloquea red/llavero) | Detecta si hay IA (Apple Intelligence o proveedor de Ajustes) y/o traducción rápida de macOS. |

### Acciones propuestas
| id | Qué hace | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `tasks.list` | Lista tareas (pendientes primero) y resumen de hoy. | `{ filter?: "all"\|"pending"\|"done" }` | `{ items: [{ id, text, done, created_ms, done_ms?, meeting? }], pending, done_today, total_today }` | **`read`** (productividad local, sin secretos típicos). | **S** |
| `tasks.add` | Crea una tarea nueva. | `{ text: string }` | `{ id, text, pending }` | **`act`** (explícito en [PLAN_ATIC_CONECTADO.md:136](../docs/PLAN_ATIC_CONECTADO.md#L136)). | **S** |
| `tasks.toggle` | Marca/desmarca una tarea como hecha. | `{ id: number }` | `{ id, done }` | **`act`**. | **S** |
| `tasks.remove` | Elimina una tarea. | `{ id: number }` | `{ id, removed: bool }` | **`act`**. | **S** |
| `tasks.clear_done` | Borra todas las tareas hechas. | `{}` | `{ removed: number }` | **`act`**. | **S** |
| `tasks.import_meetings` | Importa tareas pendientes desde resúmenes de Reuniones. | `{}` | `{ added: number }` | **`act`**. | **S** |
| `notes.get_scratchpad` | Lee el bloc (`scratchpad.json`). | `{}` | `{ body }` | **`read`** (o `sensitive` si el usuario suele guardar notas privadas; argumentar en UI). | **S** |
| `notes.set_scratchpad` | Reemplaza o agrega texto al bloc (`scratchpad.json`). | `{ body: string, mode?: "replace"\|"append" }` | `{ ok: true, len }` | **`act`**. | **S** |
| `snippets.list` | Lista fragmentos guardados (enmascarados si tienen secretos). | `{ query?: string }` | `{ items: [{ id, name, aliases, preview, secret, has_vars }] }` | **`read`** (enmascarado con `secrets::mask`, que ya usa `Snippet::new` en [snippets.rs:139](../apps/atic/src/snippets.rs#L139)). | **S** |
| `snippets.get` | Obtiene el cuerpo expandido de un fragmento. | `{ id: string, expand?: bool }` | `{ id, name, body, secret }` | **`sensitive`** si `secret == true`, **`read`** si no. | **S** |
| `prompts.list` | Lista prompts propios de dictado o resumen. | `{ kind?: "dictation"\|"summary" }` | `{ prompts: [{ id, kind, name, text }], active_dictation? }` | **`read`**. | **S** |
| `prompts.save` | Crea o actualiza un prompt propio. | `{ id?: string, kind: "dictation"\|"summary", name: string, text: string }` | `{ id, name, kind }` | **`act`**. | **S** |

### Trampas
- `snippets::save_pad` / `load_pad` son privados hoy y el `SnippetsPanel` guarda el bloc con debounce de 600 ms ([snippets.rs:105](../apps/atic/src/snippets.rs#L105)); si el panel está abierto con un borrador en su `TextArea`, una escritura externa podría ser pisada al guardar. Conviene recargar o notificar por canal.
- `prompts.rs` usa `std::fs::write` en vez de `write_atomic` ([prompts.rs:90](../apps/atic/src/prompts.rs#L90)).
- `text_window.rs` es solo ventana de UI (`TextWindow::open` requiere `&mut App`); para OCR/traducción sin ventana, llamar directo a `ocr::recognize` y `text_window::translate` (no a `TextWindow`).
- Traducción rápida (`Engine::Quick`) **solo existe en macOS**; en Windows sin proveedor de IA configurado, no se puede traducir ([text_window/translate.rs:9](../apps/atic/src/text_window/translate.rs#L9)).

---

## 3. Capturas y grabación de pantalla

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `atic_capture::monitors::enumerate()` / `virtual_screen()` | [crates/capture/src/monitors/mod.rs:44](../crates/capture/src/monitors/mod.rs#L44), [59](../crates/capture/src/monitors/mod.rs#L59) | **Sí** | Windows: píxeles físicos; macOS: **puntos** con `scale` aparte. |
| `atic_capture::windows::enumerate_candidates(...)` | [crates/capture/src/windows/mod.rs:19](../crates/capture/src/windows/mod.rs#L19), [21](../crates/capture/src/windows/mod.rs#L21) | **Sí** | `hwnd` es `HWND` en Windows y `CGWindowID` en macOS. |
| `atic_capture::engine::capture_rect(rect, cursor)` / `capture_window(...)` | [crates/capture/src/engine/mod.rs:18](../crates/capture/src/engine/mod.rs#L18), [24](../crates/capture/src/engine/mod.rs#L24) | **Sí** | En macOS exige permiso de Grabación de Pantalla; si falta, devuelve el fondo sin apps. |
| `capture::save(&frame, region)` | [capture.rs:704](../apps/atic/src/capture.rs#L704) | **Casi** | Guarda PNG en `captures_dir()` y **además escribe al portapapeles** con `clip_image::write` ([capture.rs:711](../apps/atic/src/capture.rs#L711)); en macOS conviene evitar `NSPasteboard` desde hilo de fondo o despacharlo al hilo principal. |
| `capture::include_cursor()` | [capture.rs:315](../apps/atic/src/capture.rs#L315) | **Sí** | Lee preferencia actual. |
| `paths::captures_dir()` | [capture.rs:698](../apps/atic/src/capture.rs#L698) | **Sí** | Para listar capturas recientes. |
| `platform::{macos,win32}::ocr::recognize` / `recognize_lines` | [platform/macos/ocr.rs:38](../apps/atic/src/platform/macos/ocr.rs#L38), [platform/win32/ocr.rs:33](../apps/atic/src/platform/win32/ocr.rs#L33) | **Sí** (diseñadas para hilo de fondo) | Vision (macOS) o `Windows.Media.Ocr` (Windows). |
| `redact::sensitive_areas(lines)` | [redact.rs:95](../apps/atic/src/redact.rs#L95) | **Sí** (pura) | Detecta correos, RUT, teléfonos, tarjetas, IPs, tokens y claves tras OCR. |
| `screen_recording::recent_recordings(limit)` / `recordings_dir()` | [screen_recording.rs:465](../apps/atic/src/screen_recording.rs#L465), [485](../apps/atic/src/screen_recording.rs#L485) | **Sí** (disco) | Lista MP4 grabados recientes. |
| `screen_recording::RecordOptions::load()` / `save()` | [screen_recording.rs:54](../apps/atic/src/screen_recording.rs#L54), [61](../apps/atic/src/screen_recording.rs#L61) | **Sí** (disco) | Opciones (`mic`, `system`, `show_pill`, `smooth_cursor`). |
| `ScreenRecording` (controlar grabación en curso) | [screen_recording.rs:139](../apps/atic/src/screen_recording.rs#L139) | **No** | Vive en `Pill` (`pill.screen_rec`). Arrancar/pausar/detener necesita puente al hilo de UI o moverlo a un controlador compartido con `Arc<Mutex<...>>`. |
| `scroll_capture::Stitcher` | [scroll_capture.rs:5](../apps/atic/src/scroll_capture.rs#L5) | Sí (pura) | Sin sentido como acción directa sin interacción de scroll del usuario. |
| `shelf.rs` | [shelf.rs:135](../apps/atic/src/shelf.rs#L135) | **No** | `Pill::show_shelf` es pura UI (`RenderImage` + `Tween`). |

### Acciones propuestas
| id | Qué hace | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `capture.monitors` | Enumera pantallas conectadas (`id`, `bounds`, `work_area`, `is_primary`, `scale`). | `{}` | `{ monitors: [...] }` | **`read`** (geometría, sin contenido visual). | **S** |
| `capture.windows` | Lista ventanas candidatas capturables (título, bounds, pid, monitor). | `{}` | `{ windows: [{ hwnd, title, bounds, process_id, monitor_id }] }` | **`read`** (títulos de ventanas abiertas; podría considerarse `sensitive` si se teme exponer pestañas privadas, pero normalmente `read` es razonable). | **S** |
| `capture.take` | Toma captura silenciosa (sin mira) de un monitor, región o ventana, la guarda en PNG y opcionalmente la copia al portapapeles. | `{ monitor_id?: string, window_id?: number, region?: { x, y, w, h }, include_cursor?: bool, copy?: bool (default false), show_shelf?: bool }` | `{ path, width, height, bytes }` | **`sensitive`** (fotografía la pantalla del usuario; igual que `phone.take_photo` y «pantalla» en [PLAN_ATIC_CONECTADO.md:138](../docs/PLAN_ATIC_CONECTADO.md#L138)). | **M** |
| `capture.recent` | Lista capturas PNG recientes de la carpeta de capturas. | `{ limit?: number (default 10) }` | `{ items: [{ path, width?, height?, created_ms }] }` | **`read`** (solo metadatos y rutas). | **S** |
| `capture.ocr` | Extrae texto de una imagen PNG existente (captura o ruta) con OCR del sistema. | `{ path: string, detect_sensitive?: bool }` | `{ text, sensitive_areas?: [{ x, y, w, h }] }` | **`read`** (el archivo ya fue elegido/pasado; si lee la pantalla en vivo junto con `capture.take`, esa parte ya es `sensitive`). | **S** |
| `screen.recordings` | Lista grabaciones de pantalla recientes (`.mp4`). | `{ limit?: number (default 10) }` | `{ recordings: [{ path, size, modified_ms }] }` | **`read`**. | **S** |
| `screen.record_status` | Dice si hay una grabación de pantalla en curso, en pausa o guardando. | `{}` | `{ active, paused, clock?, notices? }` | **`read`**. | **S** |
| `screen.record_stop` | Detiene y guarda la grabación de pantalla activa. | `{}` | `{ ok: true }` | **`act`** (requiere puente al hilo UI hacia `pill.screen_rec`). | **M** |

### Trampas
- **Permiso macOS:** `capture::freeze` llama a `platform::permissions::ensure_screen_capture()` ([capture.rs:169](../apps/atic/src/capture.rs#L169)), que puede abrir el panel de Ajustes del Sistema si falta permiso. En una acción headless, conviene solo **verificar** el permiso y devolver `unavailable` con mensaje claro en vez de abrir UI inesperada.
- **Unidades de coordenadas:** en macOS `monitors::enumerate()` devuelve **puntos**; en Windows **píxeles físicos**. Documentarlo en el esquema JSON de `capture.take`.
- **Overlay excluido / `show_shelf`:** si se quiere mostrar el estante tras capturar, hay que despachar `pill.show_shelf` al hilo principal.
- **Ventana abierta / `smooth_cursor`:** `RecordOptions.smooth_cursor` es solo macOS ([screen_recording.rs:33](../apps/atic/src/screen_recording.rs#L33)).

---

## 4. Reuniones

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `meetings::data::Source::open()` | [meetings/data.rs:63](../apps/atic/src/meetings/data.rs#L63) | **Sí** (SQLite + JSON, abre conexión fresca en cada uso) | Soporta `MEETINGS_DEMO=1` y `MEETINGS_DATA_DIR`. |
| `Source::list()` / `transcript(id)` / `summary(id)` / `folder(id)` | [meetings/data.rs:78](../apps/atic/src/meetings/data.rs#L78)–[102](../apps/atic/src/meetings/data.rs#L102) | **Sí** | No requiere ventana de Reuniones abierta. |
| `meetings::digest::list()` / `load(id)` / `digest_summary(body)` | [meetings/digest.rs:59](../apps/atic/src/meetings/digest.rs#L59), [77](../apps/atic/src/meetings/digest.rs#L77), [99](../apps/atic/src/meetings/digest.rs#L99) | **Sí** | Resumen ya separado en secciones y tareas. |
| `meetings::search::normalize` / `terms` / `find` / `doc_text` | [meetings/search.rs:76](../apps/atic/src/meetings/search.rs#L76)–[156](../apps/atic/src/meetings/search.rs#L156) | **Sí** (pura; hoy `pub(super)`) | Reutilizable si se sube a `pub(crate)` para búsqueda de texto completo. |
| `meetings::export::markdown` / `docx` / `pdf` / `write` / `file_name` | [meetings/export.rs:55](../apps/atic/src/meetings/export.rs#L55), [89](../apps/atic/src/meetings/export.rs#L89), [170](../apps/atic/src/meetings/export.rs#L170), [204](../apps/atic/src/meetings/export.rs#L204), [253](../apps/atic/src/meetings/export.rs#L253) | **Sí** (pura/disco) | Arma MD, DOCX y PDF sin dependencias externas ni UI. |
| `meetings::pipeline::transcribe(paths, id)` | [meetings/pipeline.rs:187](../apps/atic/src/meetings/pipeline.rs#L187) | **Sí** (lanzado en hilo; `RUNNING` global con `Mutex`) | Evita doble transcripción con `Claim`. Devuelve `UnboundedReceiver<Update>` (progreso + `Done`). |
| `meetings::pipeline::summarize(paths, id, request)` | [meetings/pipeline.rs:498](../apps/atic/src/meetings/pipeline.rs#L498) | **Sí** (hilo + `Claim`) | Soporta `template`, `custom` y `model`. También `summary_ready(paths)` ([pipeline.rs:423](../apps/atic/src/meetings/pipeline.rs#L423)). |
| `meetings::pipeline::rename(paths, id, title)` / `delete(paths, id)` | [meetings/pipeline.rs:795](../apps/atic/src/meetings/pipeline.rs#L795), [801](../apps/atic/src/meetings/pipeline.rs#L801) | **Sí** (disco/SQLite) | Limpia título con `clean_title`. |
| `meetings::pipeline::send_mail(paths, mail)` / `parse_recipients` | [meetings/pipeline.rs:818](../apps/atic/src/meetings/pipeline.rs#L818), [854](../apps/atic/src/meetings/pipeline.rs#L854) | **Sí** (bloquea red/SMTP o `mailto:`) | Envía correo real usando `atic-mailer`. |
| `meetings::Studio` (`studio(cx)`) | [meetings/recorder.rs:97](../apps/atic/src/meetings/recorder.rs#L97) | **No** (`Entity<Studio>` global de GPUI) | `start_recording` ([656](../apps/atic/src/meetings/recorder.rs#L656)), `stop_recording` ([731](../apps/atic/src/meetings/recorder.rs#L731)), `toggle_recording` ([648](../apps/atic/src/meetings/recorder.rs#L648)) y `stage()` ([525](../apps/atic/src/meetings/recorder.rs#L525)) requieren `App`/`Context`. |

### Acciones propuestas
| id | Qué hace | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `meetings.list` | Lista reuniones grabadas (sin contenido). | `{ limit?: number (default 20), status?: string }` | `{ meetings: [{ id, title, started_at, duration_secs, status, has_transcript, has_summary }] }` | **`read`** (explícito en [PLAN_ATIC_CONECTADO.md:135](../docs/PLAN_ATIC_CONECTADO.md#L135)). | **S** |
| `meetings.get` | Devuelve resumen estructurado (secciones + tareas) y opcionalmente transcripción paginada. | `{ id: string, include_transcript?: bool (default false), offset?: number, limit?: number }` | `{ meeting, summary?, sections?, tasks?, transcript?: { language, total_segments, segments } }` | **`read`** si solo lee resumen/metadata; **`sensitive`** (o al menos documentar el compromiso) para transcripción completa porque suele contener conversaciones privadas de terceros — dado D4 (agentes externos ven todo), conviene separar `meetings.summary` (`read`) y `meetings.transcript` (`read` con nota o `sensitive`). | **S** |
| `meetings.summary` | Lee el resumen y las tareas extraídas de una reunión (o de la última con `id: "latest"`). | `{ id?: string }` | `{ id, title, started_at, summary, sections, tasks }` | **`read`** (caso estrella del plan F2: «arma la tarea con la transcripción de la última reunión»). | **S** |
| `meetings.transcript` | Lee la transcripción con marcas de tiempo y hablantes (paginada por segmentos). | `{ id?: string, offset?: number, limit?: number }` | `{ id, title, language, total, segments: [{ start_ms, end_ms, speaker, speaker_name?, text }] }` | **`read`** si el usuario asume que la pill es de confianza local, o **`sensitive`** si quieres pedir permiso a agentes externos antes de exponer conversaciones enteras. Mi recomendación: **`read`** para `meetings.summary` y **`sensitive`** (o configurable) para `meetings.transcript` crudo, alineado con que el plan cita explícitamente «lista de reuniones» como `read`. | **S** |
| `meetings.search` | Busca por título, resumen y transcripción en todas las reuniones. | `{ query: string, limit?: number }` | `{ hits: [{ id, title, started_at, match: "title"\|"content", snippet? }] }` | **`read`**. | **S** |
| `meetings.export` | Exporta una reunión a `md`, `docx` o `pdf` y devuelve la ruta (o el markdown directo). | `{ id: string, format: "md"\|"docx"\|"pdf", path?: string }` | `{ path?, markdown?, format }` | **`act`** (escribe un archivo en disco) o **`read`** si `format: "md"` sin `path`. | **S** |
| `meetings.rename` | Cambia el título de una reunión. | `{ id: string, title: string }` | `{ id, title }` | **`act`**. | **S** |
| `meetings.transcribe` | Lanza la transcripción (Groq, Parakeet o Apple) y devuelve estado/progreso. | `{ id: string, wait?: bool }` | `{ id, status: "running"\|"done"\|"failed", progress?, error? }` | **`act`** (puede consumir cuota de Groq y enviar audio a la nube si el backend es Groq; considerar `sensitive` si el backend no es local). | **M** |
| `meetings.summarize` | Genera o regenera el resumen con plantilla, prompt propio o modelo. | `{ id: string, template?: string, prompt_id?: string, model?: string }` | `{ id, status: "running"\|"done"\|"failed", progress?, summary? }` | **`act`** (misma nota: puede enviar la transcripción a un proveedor externo según Ajustes). | **M** |
| `meetings.record_status` | Estado de la grabadora (`idle`, `confirm`, `starting`, `recording`, `stopping`), duración y última reunión. | `{}` | `{ stage, elapsed_secs?, title?, jobs }` | **`read`** (requiere snapshot atómico desde `Studio`). | **S** |
| `meetings.record_start` | Empieza a grabar una reunión (micrófono + audio sistema). | `{ allow_bluetooth?: bool }` | `{ stage }` | **`sensitive`** (abre el micrófono y graba audio ambiente/llamadas). | **M** |
| `meetings.record_stop` | Detiene la grabación activa y guarda los WAV. | `{}` | `{ stage, id? }` | **`act`**. | **M** |
| `meetings.send_mail` | Envía el resumen por correo (`atic-mailer`). | `{ id: string, to: string[], subject?: string }` | `{ outcome }` | **`sensitive`** — **no** es `send_out`: la decisión D3 solo dejó abierto `send_out` porque *el celular emparejado es de confianza*. Mandar un correo a terceros arbitrarios fuera del equipo debe pedir confirmación siempre. | **M** |

### Trampas
- **Trabajo largo vs timeout HTTP:** transcribir y resumir tardan minutos; igual que `editor-bridge`, deben devolver `{ status: "running", progress }` inmediatamente y dejar consultar el estado (o esperar máximo ~40 s).
- **Motor de transcripción:** en macOS el default `"local"` usa la voz del sistema (`platform::apple`), en Windows cae a Groq (requiere llave `SecretKind::GroqApiKey` del llavero). Parakeet (`local_stt.rs`) no existe en Mac Intel ([local_stt.rs:33](../apps/atic/src/local_stt.rs#L33)).
- **Resúmenes automáticos disparan `tasks::import_summary`:** al llamar `pipeline::summarize`, las tareas nuevas se importan solas a `tasks.json` ([tasks.rs:201](../apps/atic/src/tasks.rs#L201)).
- **Privacidad de grabación:** `meetings.record_start` requiere pasar por el hilo principal hacia `Studio`, y si no hay permiso de micrófono/audio de sistema debe devolver `unavailable`.

---

## 5. Dictado

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `Dictation` (`phase`, `live_text`, `level`, `recording`, `start`, `stop`, `take_ready`) | [dictation.rs:92](../apps/atic/src/dictation.rs#L92)–[281](../apps/atic/src/dictation.rs#L281) | **Sí** (`Arc<Mutex<Inner>>` + atomics) | Pero hoy la instancia vive en `Pill.dictation` ([main.rs:1067](../apps/atic/src/main.rs#L1067)), no en un global. |
| `dictation_link::live()` / `request()` | [dictation_link.rs:75](../apps/atic/src/dictation_link.rs#L75), [84](../apps/atic/src/dictation_link.rs#L84) | **Sí** (`Mutex`/archivo) | Ya expone el estado vivo (`phase`, `level`, `confirmed`, `volatile`) y un toggle entre procesos (Atic Code ↔ pill). |
| `local_stt::state()` / `ready()` / `start_download()` | [local_stt.rs:89](../apps/atic/src/local_stt.rs#L89), [103](../apps/atic/src/local_stt.rs#L103), [112](../apps/atic/src/local_stt.rs#L112) | **Sí** (`Mutex` global) | Estado y descarga de Parakeet (671 MB). |

### Acciones propuestas
| id | Qué hace | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `dictation.status` | Estado actual del dictado (`idle`, `listening`, `transcribing`), nivel, texto en vivo y si Parakeet está listo. | `{}` | `{ phase, level, confirmed, volatile, local_model_ready }` | **`read`** (mientras está en reposo, `confirmed` y `volatile` van vacíos por [dictation_link.rs:32](../apps/atic/src/dictation_link.rs#L32)). | **S** |
| `dictation.toggle` | Inicia o detiene el dictado por voz. | `{}` | `{ requested: true }` | **`sensitive`** (abre el micrófono y al detener pega texto en la app activa). | **S** |
| `dictation.stop` | Detiene un dictado activo si está escuchando. | `{}` | `{ phase }` | **`act`**. | **S** |

### Trampas
- **Pegado automático:** el flujo normal de `Dictation` pega el resultado en la ventana activa al terminar (`Pill::update_dictation` toma `take_ready()` y pega). Un agente que solo quiera *transcribir* voz sin teclear en la app del usuario no tiene hoy un modo «no pegar» en `Dictation`.
- **Motor por plataforma:** dictado en vivo (`confirmed`/`volatile`) solo existe con la voz de macOS ([dictation.rs:66](../apps/atic/src/dictation.rs#L66)); en Windows y con Groq/Parakeet queda vacío hasta terminar.
- **No hay `dictation.start` sin target:** `dictation_link::request()` hace toggle ciego; para `start`/`stop` explícito habría que compartir un `Dictation` (o `Arc`) con el registro.

---

## 6. Sistema

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `system::os::Backend` (`send(Cmd)`, `read(Want)`) | [system/os.rs:207](../apps/atic/src/system/os.rs#L207)–[233](../apps/atic/src/system/os.rs#L233) | **Sí** (`Clone` + `mpsc::Sender<Cmd>`, hilo propio `sistema`) | **El mejor patrón ya listo en la app**: un solo `Backend` se crea en [main.rs:1486](../apps/atic/src/main.rs#L1486) y es clonable y `Send`. Falta solo pasar un clone al registro de acciones. |
| `Cmd::Volume`, `Mute`, `AppVolume`, `Brightness`, `Awake`, `MicMute`, `Output`, `Close`, `Force`, `StopServer`, `Mode`, `Primary`, `Mirror`, `Dark`, `ConnectDisplay`, `Read` | [system/os.rs:175](../apps/atic/src/system/os.rs#L175)–[201](../apps/atic/src/system/os.rs#L201) | **Sí** | `outcomes` (`Arc<Mutex<Vec<Outcome>>>`) recoge errores/resultados de cerrar apps/servidores/pantallas. |
| `system::os::set_dark(dark)` | [system/os.rs:317](../apps/atic/src/system/os.rs#L317) | **Sí** | Cambia el modo oscuro solo si no coincide ya. |
| `launcher::system_action(Action::Lock \| Sleep \| Mute \| Trash \| DarkMode)` | [launcher.rs:2211](../apps/atic/src/launcher.rs#L2211) (Win), [2289](../apps/atic/src/launcher.rs#L2289) (macOS) | **Sí** | **Ojo:** `Trash` en Win/macOS abre confirmación del SO en otro hilo; `Lock` usa `SACLockScreenImmediate` (privada) en macOS; `Mute` en Win usa `keybd_event(VK_VOLUME_MUTE)` (preferir `Cmd::Mute` de `Backend`). |
| `system::servers::list()` / `stop(pid)` | [system/servers.rs:166](../apps/atic/src/system/servers.rs#L166), [171](../apps/atic/src/system/servers.rs#L171), [207](../apps/atic/src/system/servers.rs#L207), [236](../apps/atic/src/system/servers.rs#L236) | **Sí** | **Solo Windows** hoy; en macOS son stubs que devuelven vacío/error. |
| `system::space::scan` / `trash_size` / `trash` / `empty_trash` | [system/space.rs:111](../apps/atic/src/system/space.rs#L111), [596](../apps/atic/src/system/space.rs#L596), [691](../apps/atic/src/system/space.rs#L691), [699](../apps/atic/src/system/space.rs#L699) | **Sí** (disco/Papelera) | `scan_installers()` ([544](../apps/atic/src/system/space.rs#L544)) toca Descargas (pide permiso en macOS). |

### Acciones propuestas
| id | Qué hace | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `system.status` | Lectura completa bajo demanda: volumen, mute, mic_mute, batería, awake, pantallas, salidas de audio, modo oscuro y opcionalmente `audio`, `procs`, `vitals`, `servers`. | `{ audio?: bool, procs?: bool, displays?: bool, vitals?: bool }` | Snapshot serializado a JSON | **`read`**. | **S** |
| `system.set_volume` | Ajusta el volumen general (0–100) o silencio. | `{ level?: number (0..100), muted?: bool }` | `{ volume, muted }` | **`act`**. | **S** |
| `system.set_mic_mute` | Silencia o activa el micrófono por defecto. | `{ muted: bool }` | `{ mic_muted }` | **`act`**. | **S** |
| `system.set_app_volume` | Ajusta el volumen de una app por PID. | `{ pid: number, level: number (0..100) }` | `{ pid, level }` | **`act`**. | **S** |
| `system.set_output` | Cambia la salida de audio por defecto. | `{ id: string }` | `{ output }` | **`act`**. | **S** |
| `system.set_brightness` | Cambia el brillo (0–100) de la pantalla interna o un monitor DDC/CI. | `{ display?: "internal"\|number, level: number (0..100) }` | `{ display, level }` | **`act`**. | **S** |
| `system.set_awake` | Activa/desactiva «café» (evitar suspensión). | `{ enabled: bool }` | `{ awake }` | **`act`**. | **S** |
| `system.set_dark` | Activa/desactiva el modo oscuro del sistema. | `{ dark: bool }` | `{ dark }` | **`act`**. | **S** |
| `system.set_display_mirror` | Duplica o extiende pantallas. | `{ mirrored: bool }` | `{ mirrored }` | **`act`**. | **S** |
| `system.set_display_primary` | Marca una pantalla como principal. | `{ display: "internal"\|number }` | `{ display }` | **`act`** (o `sensitive` si desacomoda el escritorio del usuario). | **S** |
| `system.lock` | Bloquea la pantalla. | `{}` | `{ ok: true }` | **`sensitive`** (corta la sesión visible del usuario). | **S** |
| `system.sleep` | Suspende el equipo. | `{}` | `{ ok: true }` | **`sensitive`** (corta red y tareas activas). | **S** |
| `system.close_app` | Pide cerrar una app (`WM_CLOSE` / equivalente macOS) o forzar cierre. | `{ stem: string, force?: bool }` | `{ ok, message }` | **`act`** (cerrar limpio) / **`sensitive`** (si `force: true`: pierde trabajo sin guardar). | **S** |
| `system.servers` | Lista servidores de desarrollo levantados (solo Windows hoy). | `{}` | `{ servers: [{ pid, ports, label, project?, age?, connections, idle }] }` | **`read`** (`available: false` en macOS con motivo). | **S** |
| `system.stop_server` | Detiene un servidor local por PID (solo Windows hoy). | `{ pid: number, name?: string }` | `{ ok, message }` | **`act`** (`available: false` en macOS). | **S** |
| `system.trash_size` | Tamaño actual de la Papelera. | `{}` | `{ bytes }` | **`read`**. | **S** |

### Trampas
- **Solo Windows:** `system.servers` y `system.stop_server` no existen en macOS ([system/os.rs:160](../apps/atic/src/system/os.rs#L160), [system/servers.rs:166](../apps/atic/src/system/servers.rs#L166)). Deben reportar `available: false` con motivo claro.
- **CPU y red en primera lectura:** `vitals()` calcula CPU y tasas de red como delta entre dos muestras; la primera lectura tras arrancar devuelve `0.0` ([system/win.rs:124](../apps/atic/src/system/win.rs#L124), [system/mac.rs:136](../apps/atic/src/system/mac.rs#L136)).
- **Resolución (`Cmd::Mode`):** en la UI revierte en 15 s si no se confirma (`KEEP_FOR` en [system/mod.rs:103](../apps/atic/src/system/mod.rs#L103)); no conviene exponer `set_mode` sin ese rollback automático en el `Backend`.
- **`outcomes` compartido:** `Backend.outcomes` es una cola `Vec<Outcome>` global donde compite `SystemPanel` al leerla; para acciones HTTP que esperan confirmación (`close_app`, `stop_server`), conviene agregar un `oneshot::Sender<Outcome>` opcional al `Cmd` en vez de vaciar `outcomes`.
- **Modo oscuro en macOS:** usa `osascript` con `System Events` ([launcher.rs:2315](../apps/atic/src/launcher.rs#L2315)), que puede pedir permiso de Automatización la primera vez.
- **No exponer `system.empty_trash` sin confirmación (`sensitive`)**: borrado irreversible.

---

## 7. Ahora suena (`media`)

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `Media::track()` / `pc_track()` / `sources()` / `level()` | [media.rs:271](../apps/atic/src/media.rs#L271), [288](../apps/atic/src/media.rs#L288), [300](../apps/atic/src/media.rs#L300), [399](../apps/atic/src/media.rs#L399) | **Sí** (`Clone`, `Arc<Mutex<...>>` + atomics) | Se crea en [main.rs:1475](../apps/atic/src/main.rs#L1475) y ya se comparte con `phone` y `agents`. **Listo para pasar un clone al registro.** |
| `Media::control(Control)` / `control_on(id, Control)` | [media.rs:403](../apps/atic/src/media.rs#L403), [408](../apps/atic/src/media.rs#L408) | **Sí** (`mpsc::Sender`) | Soporta `Toggle`, `Next`, `Previous`, `Seek(s)`, `Jump(s)`, `Stop`, `Refresh`. Redirige solo al celular si la fuente activa es `PHONE_SOURCE` ([media.rs:410](../apps/atic/src/media.rs#L410)). |
| `Media::focus(id)` | [media.rs:330](../apps/atic/src/media.rs#L330) | **Sí** | Cambia la fuente principal. |
| `Media::lyrics()` / `show_lyrics()` / `set_show_lyrics(bool)` | [media.rs:375](../apps/atic/src/media.rs#L375)–[393](../apps/atic/src/media.rs#L393) | **Sí** | Devuelve letra sincronizada ya descargada (vacía si `show_lyrics` está apagado). |

### Acciones propuestas
| id | Qué hace | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `media.now_playing` | Pista actual, posición, duración, si suena, lista de fuentes y opcionalmente línea actual de letra. | `{ include_sources?: bool, include_lyrics?: bool }` | `{ track?, sources?, lyrics_line? }` | **`read`**. | **S** |
| `media.control` | Ejecuta `toggle`, `next`, `previous`, `stop`, `seek` o `jump` (en una fuente o la principal). | `{ command: "toggle"\|"next"\|"previous"\|"stop"\|"seek"\|"jump", seconds?: number, source_id?: string }` | `{ ok: true, track? }` | **`act`** (explícito en [PLAN_ATIC_CONECTADO.md:136](../docs/PLAN_ATIC_CONECTADO.md#L136)). | **S** |
| `media.focus_source` | Cambia la fuente multimedia principal. | `{ source_id: string }` | `{ ok: true }` | **`act`**. | **S** |
| `media.set_lyrics` | Enciende o apaga mostrar la letra. | `{ enabled: bool }` | `{ show_lyrics }` | **`act`**. | **S** |

### Trampas
- `Track` incluye `Arc<RenderImage>` (`art`, `backdrop`, `hero`): no intentar serializarlas; exportar solo metadatos (`id`, `title`, `artist`, `album`, `source`, `playing`, `position`, `duration`).
- `Media::lyrics()` devuelve `None` cuando `show_lyrics()` es `false` ([media.rs:387](../apps/atic/src/media.rs#L387)).
- Con `PILL_MEDIA_DEMO=1` hay pistas falsas en memoria; sigue funcionando sin crashear.

---

## 8. Pomodoro

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `Pomodoro` (`mode`, `running`, `started`, `round`, `rounds`, `today`, `remaining`, `progress`, `settings`, `toggle`, `reset`, `set_mode`, `skip`, `nudge_minutes`, `nudge_rounds`, `set_auto_start`, `set_sound`) | [pomodoro.rs:85](../apps/atic/src/pomodoro.rs#L85)–[287](../apps/atic/src/pomodoro.rs#L287) | **Lógica sí, ownership NO** | Hoy vive por valor en `Pill.pomodoro` ([main.rs:1014](../apps/atic/src/main.rs#L1014)). Hay que envolverlo en `Arc<Mutex<Pomodoro>>` (o mandar comandos por canal al hilo de la pill para que también redibuje el reloj del tab y dispare sonido/notificación al terminar). |

### Acciones propuestas
| id | Qué hace | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `pomodoro.status` | Estado del temporizador: modo, corriendo/pausado, restante, progreso, ronda y enfocados hoy. | `{}` | `{ mode, running, started, remaining_secs, progress, round, rounds, today_done, today_secs, settings }` | **`read`**. | **S** |
| `pomodoro.control` | `start`, `pause`, `toggle`, `reset`, `skip`, o `set_mode` (`focus`/`short`/`long`). | `{ command: "start"\|"pause"\|"toggle"\|"reset"\|"skip"\|"set_mode", mode?: "focus"\|"short"\|"long" }` | Igual que `pomodoro.status` | **`act`** (explícito en [PLAN_ATIC_CONECTADO.md:136](../docs/PLAN_ATIC_CONECTADO.md#L136)). | **S** |
| `pomodoro.configure` | Ajusta duraciones (`focus_min`, `short_min`, `long_min`), `rounds`, `auto_start`, `sound`. | `{ focus_min?, short_min?, long_min?, rounds?, auto_start?, sound? }` | `{ settings }` | **`act`**. | **S** |

### Trampas
- **Solo `toggle`, no `start`/`pause` explícitos:** añadir métodos idempotentes (`start`/`pause`) o revisar `running()` antes de llamar `toggle()`.
- **La ronda en curso no se persiste** en `pomodoro.json` ([pomodoro.rs:13](../apps/atic/src/pomodoro.rs#L13)); solo los ajustes y `today_done`/`today_secs`.
- **Notificación de la UI:** al mutar `Pomodoro` desde otro hilo, la pill necesita `cx.notify()` o polling existente (ya hace `tick()` en su sondeo).

---

## 9. Flip (tablero `notes/atic-tablero/note.json`)

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `flip_board::board_glance()` | [flip_board.rs:339](../apps/atic/src/flip_board.rs#L339) | **Sí** (disco) | Resumen de páginas del tablero. |
| `flip_board::load_blocks()` / `save_blocks(&blocks)` | [flip_board.rs:410](../apps/atic/src/flip_board.rs#L410), [435](../apps/atic/src/flip_board.rs#L435) | **Sí** (disco, atómico; **hoy privadas**) | Solo toca la página sin título; deja el resto del archivo intacto. |
| `flip_board::append_image_page(bytes)` | [flip_board.rs:557](../apps/atic/src/flip_board.rs#L557) | **Sí** (disco) | **Advertencia en el doc ([flip_board.rs:555](../apps/atic/src/flip_board.rs#L555)):** «solo con Flip cerrado, o lo de memoria lo pisaría al guardar». |
| `flip_pages::native_pages(blocks, count, assets)` | [flip_pages.rs:56](../apps/atic/src/flip_pages.rs#L56) | **Sí** (pura/disco) | Arma páginas nativas (textos, listas, imágenes, tinta rasterizada con `tiny-skia`) para PDF/Word/PPTX. |
| `flip_export::export(...)` | [flip_export.rs:992](../apps/atic/src/flip_export.rs#L992) | **Sí** (disco) | Exporta PDF, Word y PowerPoint sin UI. **PNG y JPEG sí requieren capturar la vista dibujada en el overlay** ([flip_pages.rs:6](../apps/atic/src/flip_pages.rs#L6)). |
| `flip::FlipView` | [flip.rs:1](../apps/atic/src/flip.rs#L1) | **No** | Esconde la ventana real del usuario y gira la captura; no exponer abrir/girar la ventana por defecto como acción de agente. |

### Acciones propuestas
| id | Qué hace | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `flip.read` | Lista las páginas del tablero con sus bloques de texto y listas de casillas. | `{ page?: number }` | `{ pages: [{ index, summary, texts, checks, image_count, has_ink }] }` | **`read`**. | **S** |
| `flip.add_text` | Agrega un bloque de texto en una página del tablero (o al final). | `{ text: string, page?: number }` | `{ id, page }` | **`act`**. | **S** |
| `flip.add_checklist` | Agrega una lista de casillas en una página (útil para pasar tareas/acuerdos de reuniones). | `{ items: string[], page?: number }` | `{ id, page }` | **`act`**. | **S** |
| `flip.add_image` | Agrega una imagen PNG/JPEG (desde ruta local) en una página nueva del tablero. | `{ path: string }` | `{ page }` | **`act`**. | **S** |
| `flip.export` | Exporta el tablero a `pdf`, `docx` o `pptx` usando `native_pages` + `flip_export::export`. | `{ format: "pdf"\|"docx"\|"pptx", path?: string }` | `{ path }` | **`act`**. | **M** |

### Trampas
- **Colisión con Flip abierto:** si el tablero está abierto en `Pill.flip`, su estado en memoria pisaría `note.json` al autoguardar (500 ms). Para todas las acciones de escritura de `flip.*`, hay que verificar si Flip está abierto y o devolver `unavailable` («Cierra Flip para editar el tablero desde un agente») o despachar la mutación a `FlipBoard` por el hilo principal.
- **Formatos raster (`png`/`jpeg`):** no funcionan sin la ventana de Flip abierta y `EXPORT_SETTLE`. Limitar `flip.export` a `pdf`/`docx`/`pptx`.

---

## 10. Color (`color.rs`)

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `color::format(u32, Format)` / `rgb_to_hsl` / `rgb_to_hsv` / `hsv_to_rgb` / `parse_hex` | [color.rs:74](../apps/atic/src/color.rs#L74)–[150](../apps/atic/src/color.rs#L150) | **Sí** (puras) | Conversión de formatos. |
| `colors.json` (recientes) | [paths.rs:16](../apps/atic/src/paths.rs#L16) | **Sí** (disco) | Historial de colores elegidos (leer archivo directo; hoy lo carga la vista). |
| `atic_capture::engine::capture_rect(1×1, false)` | [crates/capture/src/engine/mod.rs:18](../crates/capture/src/engine/mod.rs#L18), [24](../crates/capture/src/engine/mod.rs#L24) | **Sí** | Permitiría muestrear un píxel en `(x, y)` (o bajo el cursor vía `platform::control::cursor_position()`). |

### Acciones propuestas
| id | Qué hace | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `color.recent` | Lista los colores recientes guardados en `colors.json`. | `{ limit?: number }` | `{ colors: [{ hex, rgb, hsl }] }` | **`read`**. | **S** |
| `color.sample` | Muestrea el color del píxel en `(x, y)` o bajo el cursor actual. | `{ x?: number, y?: number, format?: "hex"\|"rgb"\|"hsl" }` | `{ hex, rgb, hsl, x, y }` | **`sensitive`** (lee píxeles de la pantalla; mismo criterio que `capture.take`, aunque sea 1×1). | **S** |
| `color.convert` | Convierte un color entre `hex`, `rgb` y `hsl` (utilidad menor, opcional). | `{ value: string }` | `{ hex, rgb, hsl }` | **`read`**. | **S** |

### Trampas
- **Valor bajo para agentes:** `color.convert` casi cualquier modelo lo hace solo; `color.recent` y `color.sample` sí aportan datos reales de la pantalla/usuario.
- En macOS, `color.sample` depende del permiso de Grabación de Pantalla.

---

## 11. Pizarra (`board.rs`, `photo_editor/`)

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `board::compose(&frame, shapes, scale)` | [board.rs:1380](../apps/atic/src/board.rs#L1380) | **Sí** (`tiny-skia`, sin GPUI) | Renderiza figuras/pixelado/flechas/texto sobre un `Frame` BGRA. |
| `redact::sensitive_areas(lines)` | [redact.rs:95](../apps/atic/src/redact.rs#L95) | **Sí** (pura) | Encuentra datos sensibles (RUT, correos, tarjetas, tokens, claves) sobre la salida de OCR. |
| `photo_editor::compose` | [photo_editor/compose.rs](../apps/atic/src/photo_editor/compose.rs) | **Sí** (pura/`tiny-skia`) | Encuadre/fondo de capturas editadas (sin ventana). |
| `BoardView` | [board.rs:1](../apps/atic/src/board.rs#L1) | **No** | Overlay interactivo en GPUI. |

### Acciones propuestas
| id | Qué hace | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `board.redact` | Toma una imagen PNG, detecta datos sensibles con OCR + `redact::sensitive_areas`, los pixela usando `board::compose` (`Tool::Pixelate`) y guarda un PNG nuevo. | `{ path: string, out_path?: string }` | `{ path, redacted_count, areas: [{ x, y, w, h }] }` | **`act`** (escribe una copia limpia en disco; **altísimo valor** antes de mandar una captura al celular o a un chat). | **M** |

### Trampas
- **Tipografías en `board::compose`:** `font_of` ([board.rs:792](../apps/atic/src/board.rs#L792)) usa rutas de fuente del sistema (Windows Segoe UI / macOS) para texto; el pixelado no depende de fuentes.
- Abrir la Pizarra interactiva (`board.open`) solo sirve si se quiere interacción del usuario, no para agentes.

---

## 12. Editor de grabaciones (migración del puente TCP)

Hoy ya existe un protocolo completo en [recording_editor/agent_bridge.rs:1](../apps/atic/src/recording_editor/agent_bridge.rs#L1), documentado en [EDITOR_AGENTE.md](../docs/EDITOR_AGENTE.md), y consumido por [crates/atic-mcp/src/editor.rs:1](../crates/atic-mcp/src/editor.rs#L1).

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `agent_bridge::route(&request)` | [recording_editor/agent_bridge.rs:264](../apps/atic/src/recording_editor/agent_bridge.rs#L264) | **Sí** (puente hilo→UI con `unbounded_send` + `recv_timeout(55 s)`) | **Ya está desacoplado del socket TCP.** `STATE` ([107](../apps/atic/src/recording_editor/agent_bridge.rs#L107)) es un `Mutex<State>` global con la lista de editores abiertos y sus `UnboundedSender<Call>`. Basta llamar `route()` directamente desde cada acción `editor.*` y luego retirar `ensure_server` / `editor-bridge.json`. |
| `edit_ops::describe` / `activity` / `apply` | [edit_ops.rs:1](../apps/atic/src/edit_ops.rs#L1) | **Sí** (pura) | Todo el motor de edición es lógico puro y atómico (todo o nada, 1 paso de deshacer). |

### Acciones propuestas (reemplazan `atic_editor_*`)
| id | Pedido puente actual | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `editor.list` | `list` | `{}` | `{ editors: [{ video, title, duration, focused }] }` | **`read`**. | **S** |
| `editor.state` | `state` | `{ video?: string }` | Estado completo del proyecto con índices, cabezal, undo/redo, transcripción, exportación | **`read`**. | **S** |
| `editor.frames` | `frames` | `{ video?: string, times?: number[], start?: number, end?: number, count?: number, height?: number, composed?: bool }` | `{ data, images: [{ mime, data (base64), caption }] }` | **`read`** (mismo riesgo que leer un archivo de video local ya abierto). | **S** |
| `editor.transcript` | `transcript` | `{ video?: string }` | `{ status, progress?, segments? }` | **`read`** (o `sensitive` si se iguala con `meetings.transcript`). | **S** |
| `editor.activity` | `activity` | `{ video?: string }` | Clics, rachas de escritura, tramos quietos/silencios, picos de volumen | **`read`**. | **S** |
| `editor.edit` | `edit` | `{ video?: string, ops: [...], label?: string }` | Resultados por operación + `state` resumido | **`act`** (no destructivo: solo edita el proyecto JSON y es reversible con 1 Ctrl/Cmd+Z). | **S** |
| `editor.export` | `export` | `{ video?: string, wait?: number (hasta 40) }` | `{ status: "running"\|"done"\|"failed", progress?, path? }` | **`act`**. | **S** |

### Trampas
- **Tamaño de respuesta:** `editor.frames` devuelve hasta 8 imágenes en base64 (el puente actual tolera hasta 64 MB en [crates/atic-mcp/src/editor.rs:33](../crates/atic-mcp/src/editor.rs#L33)). Verificar que `hub.rs` y `atic_run` no trunquen ni conviertan `images` en texto plano al pasarlas por MCP (hoy `atic-mcp` emite `ContentBlock::image`).
- **Solo macOS:** el editor de grabaciones todavía no existe en Windows ([EDITOR_AGENTE.md:121](../docs/EDITOR_AGENTE.md#L121)). En Windows debe reportar `available: false` («El editor de grabaciones por ahora solo está en macOS»).
- **Requiere ventana abierta:** sin editor abierto devuelve `unavailable` («Abre una grabación en el editor de Atic para poder editarla.») mapeando el código `no_editor` del puente.
- **Compatibilidad temporal:** mantener `editor-bridge.json` vivo hasta que `atic-mcp` cambie las 7 herramientas a `POST /v1/actions/run` (o las retire en favor de `atic_run`).

---

## 13. Novedades y Ajustes

### Funciones reutilizables y seguridad de hilos
| Función | Ubicación | Segura fuera del hilo UI | Notas |
| --- | --- | --- | --- |
| `whats_new::changelog()` | [whats_new.rs:68](../apps/atic/src/whats_new.rs#L68) | **Sí** (`OnceLock<Changelog>`, `include_str!`) | Datos estáticos compilados dentro del binario. |
| `Config::load` / guardado atómico | `crates/core/src/config.rs` | **Sí** (disco) | Ojo: `config.json` no se debería exponer entero a escritura arbitraria sin whitelist estricta de claves seguras. |
| `settings::open` / `open_at(Section, cx)` | [settings.rs:199](../apps/atic/src/settings.rs#L199), [245](../apps/atic/src/settings.rs#L245) | **No** (`&mut App`) | Solo útil si se agrega un `app.open_window` despachado al hilo principal. |

### Acciones propuestas (opcionales, baja prioridad)
| id | Qué hace | Input | Salida | Riesgo y justificación | Trabajo |
| --- | --- | --- | --- | --- | --- |
| `app.info` | Versión actual (`ATIC_VERSION`), plataforma (`macos`/`windows`), idioma UI y novedades de la versión instalada. | `{ include_changelog?: bool, limit_versions?: number }` | `{ version, os, language, changelog? }` | **`read`**. | **S** |
| `app.open_panel` | Abre una ventana/sección de Atic (`settings`, `meetings`, `clipboard`, `textos`, `system`, `media`, `pomodoro`, `whats_new`). | `{ panel: string, section?: string }` | `{ ok: true }` | **`act`** (requiere despacho al hilo principal). | **M** |

### Trampas
- **No exponer `config.set` genérico** ni lectura de llaves del llavero (`secrets.rs` / `atic_core::secrets`): el `config.json` incluye banderas sensibles (`native_pill`, rutas, permisos, dispositivos). Si un día hace falta ajustar algo, que sea una acción dedicada y validada.

---

## 14. Orden recomendado (las 10 acciones de mayor valor primero)

Todas las del primer lote se pueden ejecutar **fuera del hilo UI sin abrir ninguna ventana** y cubren los casos principales descritos en F2 del plan («armar la tarea con la transcripción de la última reunión, tomar una captura, revisar el clipboard, controlar música/sistema»):

1. **`meetings.list`** (`read`, S) — usa `Source::open()` directo.
2. **`meetings.summary`** (`read`, S) — usa `meetings::digest::load()`, con atajo `id: "latest"`.
3. **`meetings.transcript`** (`read`/`sensitive`, S) — paginado por segmentos; cierra el flujo principal de F2.
4. **`tasks.list` / `tasks.add` / `tasks.toggle`** (`read` / `act`, S) — `Tasks` ya es atómico en disco; falta solo un `Mutex` en proceso.
5. **`clipboard.recent` / `clipboard.search`** (`read` enmascarado con `secrets::mask`, S) — reutiliza `clipboard_owner` / `atic_clipboard::load_history` + `ocr_index`.
6. **`capture.take`** (`sensitive`, M) — captura silenciosa de monitor/ventana/región con `atic_capture::engine` + `capture::save` (separando el paso de portapapeles en macOS). Combinada con `phone.send_file` ya deja mandar capturas al celular desde un agente.
7. **`capture.ocr`** (`read`, S) — reutiliza `platform::*::ocr::recognize` + `redact::sensitive_areas` sobre PNGs existentes.
8. **`media.now_playing` y `media.control`** (`read` / `act`, S) — solo pasar un `media.clone()` al registro.
9. **`system.status`, `system.set_volume`, `system.set_brightness`, `system.set_awake`** (`read` / `act`, S) — solo pasar un `backend.clone()` (`system::os::Backend`) al registro.
10. **`editor.*` (las 7 acciones)** (`read` / `act`, S) — envolver `recording_editor::agent_bridge::route()` para consolidar el primer puente heredado dentro del registro único y preparar el retiro de `editor-bridge.json`.

**Siguientes en la cola (F2b):** `board.redact`, `pomodoro.*` (tras extraer `Arc<Mutex<Pomodoro>>`), `flip.*` (respetando bloqueo si Flip está abierto), `notes.*`/`snippets.*`, `meetings.search`/`export`/`transcribe`/`summarize`/`send_mail`, `dictation.*` y `system.servers`/`stop_server`.

---

## 15. Riesgos generales del diseño y cómo resolverlos

1. **Estado atrapado en `Pill` (requiere `Context<Pill>` o hilo principal):**
   - **Ya son `Send` + `Clone` y seguros desde cualquier hilo:** `media::Media`, `system::os::Backend`, `clipboard_owner`, `Tasks`, `prompts`, `meetings::data::Source`, `meetings::pipeline`, `local_stt`, `dictation_link`, `whats_new`, `agent_bridge::route()`.
   - **Todavía atrapados en `Pill` o como `Entity` de GPUI:** `pill.pomodoro`, `pill.dictation` (`Dictation` sí es `Clone + Send` por dentro, pero solo vive en `Pill`), `pill.screen_rec`, `meetings::Studio` (`Entity<Studio>`), `pill.shelves` y `pill.flip`.
   - **Solución:**
     - Para `pomodoro` y `dictation`: mover su estado a `Arc<Mutex<Pomodoro>>` y exponer un clone de `Dictation` en el registro al arrancar la pill (mínimo cambio, sin pasar por UI).
     - Para operaciones que **sí** necesitan el hilo principal (`meetings.record_start/stop`, `screen.record_stop`, `app.open_panel`, `flip.add_*` si Flip está abierto, `NSPasteboard` en macOS): reusar el mismo patrón que ya funciona en [recording_editor/agent_bridge.rs:197](../apps/atic/src/recording_editor/agent_bridge.rs#L197) — un `futures::channel::mpsc::unbounded()` drenado por una tarea `cx.spawn` en el hilo principal de la pill, donde cada pedido lleva un `std::sync::mpsc::Sender<Result<Value, HubFault>>` con `recv_timeout` (evitando deadlocks si la ventana está ocupada).

2. **Estados HTTP en `HubFault::status()` ([code/hub.rs:60](../apps/atic/src/code/hub.rs#L60)):**
   - Hoy `hub.rs` no contempla los tres códigos nuevos del contrato: `"unavailable"`, `"denied"` y `"failed"` caen al `_ => 400` (`bad_request`).
   - **Solución:** mapear `"unavailable" => 503`, `"denied" => 403` y `"failed" => 500` (junto con `"not_found" => 404` y `"bad_request" => 400`, que ya existen).

3. **Privacidad ampliada por D4 (agentes externos ven todas las acciones):**
   - Con `hub.json` accesible por cualquier proceso del usuario, una acción marcada `read` puede filtrar contraseñas copiadas a mano (`clipboard`), transcripciones completas de llamadas (`meetings.transcript`) o secretos en fragmentos (`snippets`).
   - **Solución:** aplicar `secrets::mask` por defecto en `clipboard.*` y `snippets.*`, exigir `sensitive` para texto crudo del portapapeles (`clipboard.read_current`, `include_raw`), para `capture.take` / `color.sample` / `meetings.record_start` / `dictation.toggle` / `system.lock` / `system.sleep`, y **especialmente** para `meetings.send_mail` (no confundirlo con `send_out`, ya que D3 solo confía en el celular emparejado).

4. **Carreras de escritura en archivos JSON compartidos:**
   - `tasks.json` y `note.json` tienen escritura atómica, pero no `Mutex` en proceso; dos `POST /v1/actions/run` simultáneos podrían perder una mutación.
   - `prompts.rs` usa `std::fs::write` (no atómico) en [prompts.rs:90](../apps/atic/src/prompts.rs#L90).
   - `scratchpad.json` y `note.json` tienen copia en memoria en `SnippetsPanel` y `FlipBoard` que pueden pisar cambios externos al autoguardar.
   - **Solución:** un `Mutex` estático por archivo en `tasks.rs`, `prompts.rs` (migrado a `write_atomic`), `snippets.rs` y `flip_board.rs`; devolver `unavailable` en `flip.*` si la vista está abierta (hasta conectar el canal al hilo UI).

5. **Imágenes en la respuesta de `POST /v1/actions/run`:**
   - `editor.frames` devuelve `images: [{ mime, data, caption }]` (hasta varios MB en base64). El contrato de `POST /v1/actions/run` (`{"id":"…","ok":true,"result":<cualquier JSON>}`) lo soporta metiéndolo dentro de `result`, pero `atic-mcp` tendrá que reconocer ese campo si quiere reenviarlo como `ContentBlock::image` en lugar de volcar megabytes de base64 al contexto del modelo.

6. **Asimetría macOS / Windows y permisos silenciosos:**
   - `system.servers` y `system.stop_server` son solo Windows; `editor.*` y traducción rápida (`Engine::Quick`) son solo macOS; `Local` STT con Parakeet no existe en Mac Intel. Todos deben reportar `available: false` con `reason` claro en vez de fallar al invocar.
   - En macOS, `capture::freeze` llama `ensure_screen_capture()` que puede abrir Ajustes del Sistema; las acciones deben **consultar** el permiso sin abrir ventanas ni diálogos del SO de sorpresa.

7. **Colisiones con `SystemPanel::outcomes`:**
   - `system::os::Backend` reporta resultados de `Close`, `Force`, `StopServer` y errores de pantalla en un `Vec<Outcome>` compartido que la UI consume. Para acciones síncronas desde HTTP, agregar un canal de respuesta opcional en `Cmd` evita perder mensajes o robarlos a la UI.

8. **Límite de tiempo en trabajos largos:**
   - Igual que hoy en `agent_bridge.rs` (`ANSWER_LIMIT = 45 s`), `meetings.transcribe`, `meetings.summarize` y `editor.export` deben retornar rápido con `{ status: "running", progress }` (o esperar como mucho ~40 s) para no exceder los 60 s de timeout de los hosts MCP.

---

**Qué quedó fuera / no verificado en ejecución:** no se modificaron archivos ni se compiló/probó nada en tiempo de ejecución (investigación estrictamente estática de solo lectura). Los detalles de cómo se integra `HubFault` con la rama en paralelo del registro quedan a cargo del agente de F0/F1.