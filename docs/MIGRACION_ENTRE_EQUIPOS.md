# Pasar Atic a otro equipo

Quien cambia de computador (Mac o Windows, en cualquier sentido) se lleva sus reuniones (audio,
transcripción, resumen, título y fecha) y, si quiere, sus capturas, textos, tablero de Flip y
ajustes. Hay dos caminos, con las mismas reglas:

- **Por la red**, entre dos equipos vinculados en «Mis equipos» (`crates/kvm`).
- **En una carpeta** (disco externo, AirDrop), para cuando no se ven.

Después: los chats de Atic Code.

## Reglas

- **Con permiso.** Por la red, el otro equipo acepta cada traspaso en su pantalla. Sin eso no se
  escribe nada.
- **Se suma, nunca se pisa.** Si algo ya está, solo se agrega lo que le falta. La única excepción
  son los ajustes, que la persona elige aparte; antes queda una copia al lado.
- **El origen no se modifica.** Traer de una copia tampoco cambia la copia.
- **Nada a medias.** Lo recibido se junta en una carpeta de paso, y la fila de la base o el archivo
  final se escriben al final y de una vez.
- **Repetir solo pasa lo que falta.** De las reuniones y las capturas se pide lo que no está; los
  textos, el tablero y los ajustes se vuelven a mandar (son chicos, salvo las imágenes del
  tablero) y, sin nada nuevo, quedan como «ya estaba».
- **Sin claves ni cuentas.** No viajan claves, tokens, sesiones, vínculos ni dispositivos. Lo que
  llega de la red o de una carpeta no es confiable: se valida antes de escribir.

## Qué viaja

Cada cosa es un `Item` (`Kind`). Las reuniones van de a una, con su fila de la base y
`phone_id` si vino del celular (`phone-meetings.json`, para no duplicarla al vincularlo en el
equipo nuevo). Lo demás usa ids reservados, que una reunión no puede tener:

| Id | Qué lleva | Cómo entra |
| --- | --- | --- |
| `atic-capturas`, `atic-capturas-2`… | `captures/` (imágenes y video, primer nivel; hasta 4.000 archivos y 15 GB por `Item`) | Las que falten por nombre. La fecha del archivo queda en la de llegada, para que la limpieza por antigüedad no las borre al tiro |
| `atic-textos` | `textos.json`: fragmentos visibles (`snippets.json` y `snippets-local.json`, sin los borrados) y el bloc | Los fragmentos sin su id ni su par nombre y texto, a `pill/snippets-local.json`; uno borrado allá no vuelve. El bloc, al final del de aquí si no estaba |
| `atic-tablero` | `note.json` y las imágenes que menciona | Sin tablero aquí, tal cual. Si hay, los bloques sin su id van en páginas nuevas a la derecha, los trazos al bloque de tinta que haya, y una imagen con el nombre de otra se renombra. Con las 10 páginas llenas, quedan en la última |
| `atic-ajustes` | `ajustes.json`, ya filtrado (abajo) | Se mezcla sobre lo que haya y conserva los campos que no conoce. Antes queda `<archivo>.antes-de-traspaso` |

Un archivo de aquí que no se entiende no se pisa: esa parte falla y las demás siguen.

Lo que se manda es una foto: los JSON se arman en `migration-outbox/` (o, al guardar en carpeta,
en `migration-copy/`), en carpetas que no cambian una vez ofrecidas.

## Ajustes

Solo viaja lo que está en las listas de `crates/core/src/migrate/settings.rs`; una prueba obliga a
clasificar cada campo nuevo de `Config`.

**`config.json`, viajan:** `language`, `auto_transcribe_after_recording`, `live_transcription`,
`live_local_lines`, `dictation_mode`, `dictation_polish`, `agents_always_on_top`,
`clipboard_always_on_top`, `snippets_always_on_top`, `system_always_on_top`, `system_alerts`,
`system_alert_cpu`, `system_alert_ram`, `system_alert_seconds`, `beep_on_start`, `ui_sounds`,
`sound_recording_start`, `sound_recording_stop`, `sound_dictation_start`, `sound_dictation_done`,
`sound_capture`, `sound_wheel_tick`, `record_tracks`, `transcribe_tracks`, `detect_meetings`,
`clipboard_history`, `launcher_currency`, `capture_shelf_side`, `capture_shelf_timeout_seconds`,
`capture_include_cursor`, `capture_click_action`, `ui_theme`, `ui_theme_custom`, `ui_language`,
`pill_tools`, `pill_more_tools`, `pill_lyrics`, `pill_agent_text`, `pill_strip_large`,
`agents_shown`, `coach_seen`, `coach_off`.

**Atajos, solo entre equipos del mismo sistema:** `global_shortcut`, `dictation_shortcut`,
`summon_pill_shortcut`, `pill_radial_shortcut`, `clipboard_shortcut`, `snippets_shortcut`,
`agents_shortcut`, `screenshot_shortcut`, `stop_recording_shortcut`, `board_shortcut`,
`color_shortcut`, `launcher_shortcut`, `window_flip_shortcut`, `code_shortcut`.

**No viajan:** `whisper_model`, `meeting_backend`, `meeting_groq_model`, `dictation_whisper_model`,
`dictation_backend`, `dictation_groq_model`, `live_engine`, `live_whisper_model`, `live_groq_model`,
`summary_backend`, `summary_model`, `summary_base_url`, `mail_backend`, `smtp_host`, `smtp_port`,
`smtp_username`, `smtp_from`, `smtp_use_tls`, `ssh_hosts`, `agent_mcp_servers`, `mic_device_id`,
`dictation_mic_device_id`, `output_device_id`, `speakers_mode`, `noise_suppression`, `show_pill`,
`pill_position`, `agents_bubble_size`, `menu_bar_mode`, `overlay_scale`, `native_pill`,
`autostart`, `onboarding_done`, `onboarding_practice_done`, `retention_days`,
`retention_auto_cleanup`, `capture_retention_hours`, `launcher_favorites`.

**De `pill/`:**

| Archivo | Viaja |
| --- | --- |
| `appearance.json` | Todo: `glass`, `rest_tint`, `read_tint`, `cover_hang`, `windows`, `glass_opacity`, `linked`, `skin`, `pill`, `custom`, `accent`, `scheme`, `contrast`, `skin_fill`, `pill_theme`, `defaults_rev` |
| `tools.json` | `ring`, `more`, `offered` |
| `photo-style.json` | `background`, `padding`, `radius`, `shadow`, `ratio` |
| `launcher.json` | `centered`, `emoji_tone` (no los favoritos ni los recientes) |
| `colors.json` | Se suman a los de aquí, hasta 8 |

El resto de `pill/` no viaja. Los valores permitidos de la apariencia están repetidos en
`settings.rs`: una variante nueva en `appearance.rs` no viaja hasta agregarla allá.

## La copia en carpeta

```text
atic-copia.json          el manifiesto: formato, fecha, equipo e items
atic-copia.en-curso      mientras se guarda (queda si se cortó)
reuniones/<id>/…         los archivos de siempre de cada reunión
datos/<id>/…             capturas, textos, tablero y ajustes
```

- Se guarda en una carpeta nueva o vacía, o encima de una copia anterior: suma lo que falta y no
  borra lo que la copia tenía. Con otras cosas adentro, no se escribe nada.
- Cada archivo se escribe como `.part` y toma su nombre ya completo. El manifiesto se escribe al
  final (también al cancelar), así que lo que alcanzó a pasar se puede traer. Si se cortó sin
  manifiesto, se vuelve a guardar en la misma carpeta y sigue.
- Una reunión que falla se cuenta y sigue; disco lleno o desconectado corta con un error.
- Antes de ofrecer nada se revisa todo: versión, ids, nombres, tamaños y que no haya enlaces.
- Traer copia a `migration-copy/` y entra por el mismo `migrate::import` de la red.

## Flujo por la red

1. Quien manda elige qué llevar, arma `inventory_all` y manda `Offer`.
2. Quien recibe calcula `wanted` y muestra una tarjeta. Si la persona acepta, abre la puerta
   (`migrate_accept`) y contesta `Answer` con lo que falta.
3. Quien manda pasa cada `Item` con `migrate_files`, de a uno (tope de 20 GB por `Item`).
4. Quien recibe lo suma con `import` y contesta `ItemDone`.
5. Al final va `Finished`: se cierra la puerta y se limpian las carpetas de paso.

## Dónde está

| Parte | Archivo |
| --- | --- |
| Las reuniones, sin red ni interfaz | `crates/core/src/migrate.rs` |
| Capturas, textos y tablero | `crates/core/src/migrate/data.rs` |
| Ajustes | `crates/core/src/migrate/settings.rs` |
| La copia en carpeta | `crates/core/src/backup.rs` |
| Los mensajes y los envíos (`CAP_MIGRATE`) | `crates/kvm/src/{proto,files,service}.rs` |
| El traspaso en la app | `apps/atic/src/migrate.rs` y `migrate_ui.rs` |

## Lo que la app tiene que hacer después de importar

La app tiene en memoria parte de lo que se importa, y si guarda desde ahí pisa lo que llegó.

| Qué entró | Qué recargar |
| --- | --- |
| Reuniones | La lista de Reuniones |
| Textos | El panel de Textos: `Local::load()` de nuevo (hoy lo carga al crearse y lo reescribe entero) y subir `PAD_VERSION`; no autoguardar un bloc viejo |
| Tablero | Con Flip abierto, su vista lo pisaría al guardar: cerrarlo o releer antes de importar |
| Capturas | La repisa y las listas de capturas |
| Ajustes | `appearance::current` (caché), la disposición de herramientas de la pill, `pill_strip_large`, los atajos globales y los paneles de Ajustes abiertos (guardan su copia de `Config`) |

Si quien recibe tiene la limpieza automática de reuniones, borraría las antiguas recién llegadas:
hay que avisarlo (`retention_would_delete`) y apagarla al aceptar, también al traer de una carpeta.
