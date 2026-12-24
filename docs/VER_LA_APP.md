# Ver la app (`atic_app`)

Un agente de Atic Code puede abrir una copia **aparte** de la app que está cambiando, sacarle
capturas (por ejemplo en claro y oscuro) y mirarlas. No toca la copia que usa la persona y no
hay clics ni teclado. Sirve para cualquier proyecto: lo que cambia va en `.atic/app.json`.

## La herramienta

`atic_app` (MCP, solo desde una conversación de Atic Code):

| `action` | Qué hace |
| --- | --- |
| `start` | Compila (si hay `build`), abre la copia y espera a que esté lista. Sobre una ya abierta, la compila y abre de nuevo |
| `screenshot` | Devuelve la imagen. Opcionales: `variant`, `region` (fracciones 0–1, para un detalle), `window` (escritorio), `path`, `width`, `height` (web) |
| `log` | La salida de la compilación y de la app (`lines`, 80 por defecto) |
| `stop` | Cierra la copia |

Cada llamada espera a lo más ~40 s; si la copia sigue compilando, contesta cómo va.

## `.atic/app.json`

Se busca en la carpeta donde trabaja la conversación (su worktree) y, si no está, en el checkout
principal. Un campo desconocido es un error.

```json
{
  "kind": "web",
  "build": {"run": "pnpm build", "timeoutS": 600},
  "run": "pnpm preview --port ${PORT} --host 127.0.0.1",
  "env": {"DATA_DIR": "${TMP}/datos"},
  "variants": [
    {"name": "claro", "colorScheme": "light"},
    {"name": "oscuro", "colorScheme": "dark"}
  ]
}
```

| Campo | Qué es |
| --- | --- |
| `kind` | `desktop`, `web` o `terminal` |
| `run`, `build` | Comandos **sin shell** (texto que se parte en palabras, o una lista). `build` puede ser `{"run", "timeoutS"}` (15 min por defecto). Las compilaciones de `atic_app` van de a una |
| `cwd` | Carpeta relativa a la raíz |
| `env` | Variables de entorno |
| `ready` | `log` (texto en la salida), `port` (`true` = `${PORT}`, o un número), `window`, `timeoutS` (120), `delayMs`. Por defecto, escritorio espera una ventana y web su puerto |
| `variants` | `name`, `env`, `args` (se agregan a `run`) y `colorScheme` (web). La primera es la de por defecto |
| `url`, `size`, `external` | Web: dirección local (`http://127.0.0.1:${PORT}/`), tamaño (1280×800) y si la página puede pedir cosas de internet (no) |
| `idleMin` | Minutos sin uso tras los que se cierra (10) |

Variables: `${WORKTREE}`, `${REPO}`, `${TMP}` (carpeta temporal de esa ejecución, que se borra al
cerrar; úsala para aislar los datos) y `${PORT}` (un puerto libre).

## Aprobación

El archivo viene del repo, o sea que puede ser ajeno. **Nada corre** hasta que la persona lo
aprueba en Atic Code: la tarjeta, sobre la caja de texto de la conversación (o de su padre),
muestra los comandos y variables. La aprobación queda por repo en `app-trust.json` de los datos
de Atic, con el contenido entero que se aprobó (no una huella); si lo que dice el archivo cambia,
se pide de nuevo. Si `app-trust.json` no se entiende, no hay nada aprobado y, antes de escribir
encima, queda una copia al lado (`.invalido`). Ningún agente ni herramienta MCP puede aprobar.

Límites: la aprobación cubre `app.json`, **no** los scripts, `Makefile` o `package.json` que ese
comando invoque; y, como con `worktree-trust.json`, un agente con permiso para escribir en todo
el disco podría tocar el archivo de aprobaciones.

## Por tipo de app

- **Escritorio** (macOS y Windows): captura solo una ventana del proceso lanzado o de sus hijos,
  por su id, sin activarla. Nunca la pantalla ni ventanas de otras apps. `run` tiene que ser el
  binario mismo (no `open` ni un lanzador que se vaya). En macOS, Atic necesita el permiso de
  Grabación de pantalla.
  **La ventana aparece en la pantalla de la persona y puede quedar al frente**: Atic no la activa,
  pero cada app decide qué hace al abrirse. Si queda del todo tapada, algunas (GPUI, Electron)
  dejan de redibujar y la captura muestra lo último que dibujaron.
- **Web**: Chrome, Edge, Brave o Chromium ya instalado (`ATIC_BROWSER` elige otro), sin
  ventana, con perfil temporal y solo direcciones de este equipo. Cada captura es una carga
  nueva de la página: no hay interacción. Sin navegador, da un error.
- **Terminal**: no hay imagen; `screenshot` devuelve la salida.

## Ciclo de vida y capturas

Una copia por conversación y tres a la vez en total. Se cierra con `stop`, al cerrar la
conversación (o el subagente), al salir de Atic o tras `idleMin` sin uso, matando su árbol de
procesos. Solo se señala lo que nació de ella. Un puerto que ya atiende otro proceso no se usa.

Las compilaciones hacen fila y cada una conserva su turno hasta que `run` quedó lanzado. Si
varias copias compilan a la misma carpeta (por ejemplo, una bajo `${REPO}` compartida entre
worktrees), **entre dos `start` el binario puede haber cambiado**: cada `start` lo vuelve a
compilar desde su worktree, pero no lo corras por fuera dando por hecho que es el tuyo. La fila es
la misma de las comprobaciones (`checks.rs`) y vale también con otro Atic abierto, pero no cubre
compilaciones lanzadas a mano. Con menos de 5 GB libres no se compila. En Windows no se puede
reemplazar un ejecutable en marcha, así que con la carpeta compartida hay que cerrar la otra copia.
Si `run` es un script que abre el binario más tarde, el turno no alcanza a protegerlo.

Las capturas (máximo 1600 px por lado) se ven en el hilo, bajo la llamada, y en la tarjeta del
subagente; al tocarlas se abren. Quedan en `app-view/<conversación>/` de los datos de Atic (las
últimas 40; las carpetas de más de 7 días se borran).

A la app no le llegan las variables `ATIC_*` del entorno de Atic, solo las que declare `env`.

## La pill de este repo

`.atic/app.json` abre una segunda pill como ventana de Atic Code con la conversación de ejemplo,
en claro u oscuro. La clave es `ATIC_DATA_DIR` (ruta absoluta): con ella la app

- guarda todo en esa carpeta (`atic_core::paths::isolated_data_dir`) y no usa el llavero;
- es solo Atic Code: sin notch, atajos, portapapeles, ícono en la barra ni candado de la pill;
- no levanta el hub ni el agente, no escucha a otra pill ni cierra la Atic Code instalada.

No aísla `HOME` (la ventana puede leer la configuración de los agentes).

En macOS la copia se abre sin activarse y sin ícono en el Dock (app accesoria), pero la ventana
está en la pantalla y se puede ver encima de otras; en Windows no está comprobado. La primera
compilación es completa y va a `<repo>/target/atic-app`, sin símbolos de depuración ni
incremental (`CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_INCREMENTAL=0`: unos 2 GB en vez de más de 10);
no hace fila con las que se lancen por fuera.
