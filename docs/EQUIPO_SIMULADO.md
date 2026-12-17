# Equipo simulado

Un segundo computador de mentira en el mismo Mac, para probar la pill sin
tener otro equipo al lado. El proceso del simulado **nunca** instala ganchos
de mouse ni de teclado, nunca inyecta entrada real, nunca captura tu
pantalla real ni toca tu portapapeles real: con la feature `simulado`, el
backend real ni siquiera se compila y el portapapeles es en memoria. Tampoco
comparte su «mouse» virtual con la pill: podría mover tu mouse de verdad a
través de ella. Lo que sí comparte, si tú aceptas el pedido, es su pantalla
sintética.

La feature es solo de desarrollo: en release no compila (hay un
`compile_error!` a propósito).

## Compilar y abrir

Desde la raíz del repo:

```bash
cargo run --locked -j 4 -p atic-kvm --features simulado --bin atic-kvm -- simular
```

Opciones (todas opcionales):

```bash
cargo run --locked -j 4 -p atic-kvm --features simulado --bin atic-kvm -- simular --nombre "Equipo simulado" --pantalla 1920x1080 --aceptar siempre --fps 30
```

- `--nombre`: el nombre con que te ves en la pill (por defecto «Equipo simulado»).
- `--pantalla ANCHOxALTO`: el tamaño de la pantalla virtual (por defecto 1920x1080).
- `--aceptar preguntar|siempre|nunca`: qué hacer cuando la pill pide ver esta pantalla (por defecto preguntar).
- `--fps`: cuadros por segundo de la pantalla sintética, de 1 a 60 (por defecto 30).

Al partir muestra su nombre y su id, y su carpeta propia. Los datos no van a
la carpeta de la pill: usa `ATIC_KVM_DIR` si lo defines, o
`atic-kvm-simulado` dentro de la carpeta de cachés de tu usuario. Si
`ATIC_KVM_DIR` apunta a la carpeta `kvm` de la pill, el simulado sale con
error. Los archivos que reciba van a `ATIC_KVM_DOWNLOADS` si lo defines, o
a `<su carpeta>/descargas`.

Escribe `ayuda` adentro para ver los comandos. `salir` (o Ctrl+C, o cerrar
la entrada) termina con código 0 y el cursor de la pill vuelve.

## Vincularte, en los dos sentidos

Apareces en la pill en **Equipos**, con el nombre y el id que el simulado
mostró al partir.

**La pill se vincula contigo:** en el simulado escribe `esperar`. En la
pill, en Equipos, elige «Equipo simulado» y vincúlalo. El simulado muestra
el código de 6 dígitos en tu terminal: escríbelo en la pill.

**Tú te vinculas con la pill:** en el simulado escribe `vincular` (te lista
los equipos de la red) o `vincular <id>` con el id de la pill. Escribe
el código que muestra la ventana de la pill.

Si ya estabas vinculado, el simulado se conecta solo al partir y reintenta
cada pocos segundos mientras no haya sesión.

## Qué probar

| Qué probar | Comando (en el simulado) | Qué deberías ver |
| --- | --- | --- |
| Cruce de cursor | Mueve el cursor real de la pill hacia el borde donde está el simulado (el lado que acordaron en Equipos) | El cursor cruza y en la terminal del simulado lees «está usando este equipo»; en su pantalla sintética el cursor virtual aparece por ese borde y se mueve contigo. Vuelve cruzando de vuelta por ese borde |
| Yield (el dueño recupera su equipo) | Con el cursor de la pill en el simulado: `usar 3` | El cursor vuelve a la pill al tiro, con motivo de uso local; el simulado dice que usaste este equipo |
| Red cortada | `red cortar 45` | Silencio total: del otro lado se vive una caída de verdad. Con el cursor en el simulado vuelve solo en unos 3 s. Sin el cursor allá la sesión aguanta unos 30 s antes de darse por cortada: un corte de 10 s ni se nota y uno de 45 s sí dice «se desconectó». Al pasar el corte, se restablece sola |
| Corte limpio | `red cerrar` | Las sesiones se cortan limpio y vuelven a conectarse solas |
| La pill ve esta pantalla | En la pill pide ver la pantalla del simulado (o parte con `--aceptar siempre`) | Te pregunta en la terminal: `aceptar` / `rechazar`. Si aceptas, ves el patrón animado con contador, el cursor virtual moviéndose encima, y dos monitores para probar el selector |
| Tú ves la pantalla de la pill | `ver`, y `dejar` para terminar | Cada 2 segundos: cuadros/s, kbps, resolución y última marca de tiempo. No guarda ningún cuadro a disco |
| Control sobre la pantalla sintética | `control si` (viene apagado) | Mientras la pill mira esta pantalla, su puntero sobre el video mueve el cursor virtual que se ve dibujado en el cuadro. `control no` lo apaga |
| Pedir permisos | `pedir control` y después `ver`, o `pedir portapapeles` | En el notch de la pill aparece el pedido con sus respuestas |
| Texto en ambos sentidos | `copiar texto hola` y `pegar`; al revés, copia algo en la pill | El texto llega al portapapeles virtual y sale por el camino normal; `pegar` te lo muestra acá (recortado a 60 caracteres) |
| Imagen | `copiar imagen` | Llega una imagen sintética 96×64 a la pill; `pegar` acá dice «una imagen de 96×64» |
| Archivos | `enviar "mi archivo.png" otra-carpeta` (comillas si hay espacios); o `copiar archivo <ruta>` | Quedan en las Descargas del otro. Lo que te manden a ti queda en `<tu carpeta>/descargas` y la terminal te muestra la ruta |
| Progreso y cancelar | `enviar` con un archivo de varios GB y, mientras va, `cancelar` (o cancela desde la pill) | Una línea por segundo con porcentaje y velocidad; al cancelar, los dos lados lo dicen y lo parcial se borra |
| Pausa y reanudar | Con un envío grande andando: `red cortar 45` | A los ~30 s el envío queda en pausa y, al volver la red, sigue desde donde iba, sin partir de cero |
| Estado | `estado` | Vinculados y conectados, ruta y latencia, cursor virtual (posición y si está aquí), quién mira y tus ajustes |

Movimientos, teclas y clics del cursor virtual se resumen en la terminal
(como mucho una línea cada 500 ms mientras se mueve) para no inundarla.

## Olvidar el equipo y borrar sus datos

- En la pill: Equipos → olvidar el «Equipo simulado». Con eso la pill
  deja de confiar en él.
- Para borrar los datos del simulado: sal del simulado (`salir`) y borra
  su carpeta:
  - macOS: `~/Library/Caches/atic-kvm-simulado`
  - Linux: `~/.cache/atic-kvm-simulado`
  - Windows: `%LOCALAPPDATA%\atic-kvm-simulado`
  - O la que le hayas dado con `ATIC_KVM_DIR`.

```bash
rm -rf ~/Library/Caches/atic-kvm-simulado
```

## Dos simulados entre sí (sin la pill)

Puedes correr dos instancias, cada una con su carpeta, y probar el vínculo,
el portapapeles, los archivos y la pantalla entre ellas (ninguna comparte
mouse, así que entre simulados no hay cruce de cursor: eso es solo con la
pill):

Terminal 1:

```bash
ATIC_KVM_DIR=/tmp/atic-kvm-sim-a cargo run --locked -j 4 -p atic-kvm --features simulado --bin atic-kvm -- simular --nombre "Simulado A"
```

Terminal 2:

```bash
ATIC_KVM_DIR=/tmp/atic-kvm-sim-b cargo run --locked -j 4 -p atic-kvm --features simulado --bin atic-kvm -- simular --nombre "Simulado B"
```

En la 2 escribe `esperar`; en la 1, `vincular` y el código que muestra la 2.
Después: `copiar texto …` de un lado y `pegar` del otro, `enviar …`, y
`ver` entre sí.
