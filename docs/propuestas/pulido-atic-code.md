# Pulido de Atic Code

Pendientes de la sesión de pulido con hot reload (`scripts/pill-hot-mac.sh`).
Una línea por detalle. Estados: **pendiente**, **en caliente** (se ve al
guardar), **compilar** (cambia structs, `crates/*` o `../gpui-m3`: van juntos
en una compilación completa), **hecho**.

Log del hot reload: `/tmp/pill-hot.log` (`bash scripts/pill-hot-mac.sh 2>&1 | tee /tmp/pill-hot.log`).

## En caliente

- [ ] **Íconos del chat en la lista:** mostrar solo los que no están en cero, con tooltip
- [ ] **"4m" de la barra inferior:** etiqueta o tooltip que diga qué mide
- [ ] **Información repetida:** rama, terminal y proyecto en un solo lugar (encabezado = título; barra inferior = contexto)
- [ ] **Íconos de carpeta junto a «Conversaciones»:** uno solo o con tooltip; hoy no se sabe qué hace cada uno

## Compilar (probablemente)

- [ ] **Comando en curso legible:** descripción ("Compilando la pill") + tiempo transcurrido + última línea de salida; el comando completo al expandir
- [ ] **Archivos editados a la vista:** chips `archivo +12 −3` que abren el diff; lecturas y comandos plegados
- [ ] **Grupo "Necesita tu atención"** arriba de "Trabajando": permisos pendientes, preguntas, terminados sin leer
- [ ] **Títulos de chat:** que nombren la tarea; hasta dos líneas en la lista
- [ ] **Navegador de mensajes:** vista previa al pasar el mouse (el objetivo ya es más grande: marcas de 14 px de alto y 20 de ancho)

## Hecho

- [x] **Chip de agentes bajo la caja:** solo con agentes o comandos corriendo (o su panel abierto)
- [x] **Navegador de mensajes:** se oculta si no hay al menos 32 px al lado del texto (con el panel abierto pisaba el texto)
- [x] **`PILL_CODE_SIDE=changes|files|term`:** con `PILL_CODE_CHAT=1`, abre además ese panel (term no abre si no hay consola)

## Pendiente de esta pasada

- [ ] **Cambios sin git:** hoy una tarjeta con «No es un repositorio git»; un estado vacío centrado y tranquilo
- [ ] **Código en línea en Markdown** (`gpui-m3`): sin aire a los lados («Copia~/.config/»); pide compilar gpui-m3
- [ ] **Revisar en tema claro** todo lo de esta sesión
- [x] **Hot reload de verdad:** la pill relanzada como hija pasa `GPUI_HOT_RELOAD_PID` y `vendor/gpui` lo usa; antes dx «parchaba» y la hija descartaba el parche. Ojo: las filas del hilo (lista con su closure) y `usage.rs` no siempre toman el parche; ahí, reiniciar dx (~30 s, los chats siguen)
- [x] **`PILL_CODE_CHAT=1`:** abre la conversación más reciente al arrancar (para revisar con capturas)
- [x] **Inicio más compacto:** título 28 px, tarjetas de 110 px
- [x] **Copiar bajo cada respuesta:** flota al pasar el cursor; ya no reserva una fila vacía
- [x] **Métricas de la respuesta:** solo la duración («6 min 55 s»); tok/s y primera respuesta en el globito
- [x] **Aviso de límite:** «Semana 76 %» en vez de «Semana (7 días) 76 %»
- [x] **Hechas y Pospuestas:** cabecera como «Activas» (letra chica, tenue, «Hechas (n)» + chevrón), sin fondo tonal ni «Ocultar hechas»
- [x] **Raya suelta del encabezado:** no va en macOS (los semáforos están a la izquierda)
- [x] **«Retomar · HEAD»** en la tarjeta de inicio: sin rama principal ni HEAD
- [x] **Un solo indicador de "trabajando":** sin el texto «Trabajando…» al final del chat; sin «Trabajando» por fila (queda la forma que gira); el anillo de contexto del compositor solo desde 50 %
- [x] **Pie de la barra lateral:** solo el avatar
- [x] **Chat seleccionado:** tonal neutro (`secondary_container`) con los textos de siempre
- [x] **Rama en la lista:** se oculta `main`, `master` y `HEAD`
- [x] **Filas de la lista en dos líneas:** sin rama principal ni «Lista» ya leída, la tercera línea desaparece
- [x] **Hechas:** abiertas siguen la lista en el mismo desplazamiento; cerradas, su fila queda al pie
- [x] **Barra inferior:** el aviso de límite dice su ventana («Semanal 75 %»); capas y transmitir ya tenían globito
- [x] **Encabezado:** sin el proyecto junto al título 

- [x] **"Omitir permisos" más discreto:** chip neutro con el punto rojo (falta: rojo fuerte solo al omitir algo que importa)
