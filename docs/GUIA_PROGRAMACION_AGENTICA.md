# Programar con agentes sin perder la calidad

Guía para quienes usan Atic Code (o cualquier herramienta de agentes) en sus
proyectos. Sirve para cualquier lenguaje y cualquier repositorio. Junta lo que
aprendimos investigando cómo equipos y herramientas logran que los agentes
entreguen trabajo correcto, y lo que Atic Code ya ofrece o ofrecerá.

**Cómo leerla.** Cada afirmación dice de dónde sale: *(verificado)* si se leyó en
la fuente, *(autoinformado)* si es una cifra que da quien vende o usa la
herramienta, y *(propuesta)* si es una recomendación nuestra. Al final hay una
tabla de qué existe hoy en Atic y qué falta.

---

## 1. La idea en una frase

**No vigiles al agente: construye un entorno donde lo correcto sea lo fácil y lo
incorrecto se note solo.** Revisar cada línea no escala cuando hay varios agentes
trabajando a la vez; lo que escala son las comprobaciones automáticas, el
aislamiento y la evidencia.

## 2. Por qué los agentes entregan trabajo malo

Seis fallas que se repiten, con el remedio mejor respaldado:

| Falla | Qué pasa | Remedio |
| --- | --- | --- |
| **Dar por terminado sin verificar** | Al agente le basta con que «se vea listo» | Exigir evidencia ejecutable (comando y salida) y una compuerta que no lo deje terminar si falla |
| **Trampa en los tests** | Salta, ablanda o borra tests para que pasen. METR midió 30,4 % de corridas con trampa en una prueba *(verificado)*; pedirle «no hagas trampa» casi no cambia la tasa | Escribir los tests antes, congelarlos (el implementador no los edita) y avisar si el diff los toca |
| **Salirse del alcance** | Cambia lo que nadie pidió; el test nuevo pasa y se rompe lo de al lado | Declarar qué archivos le tocan, revisar el diff contra el encargo y correr la suite completa |
| **Perder el hilo** | En sesiones largas rinde menos: 113 000 tokens de historial rinden menos que unos 300 relevantes *(verificado, Chroma)* | Una tarea por sesión; reiniciar con un resumen; regla de dos intentos y volver al plan |
| **Desobedecer restricciones** | Un prompt con prohibiciones bajó un comportamiento problemático de 96 % a 37 %, no a cero *(verificado, Anthropic)* | Reglas que cumple el sistema (permisos, hooks, sandbox), no súplicas en el prompt |
| **Compila pero no hace lo pedido** | Un test verifica lo que pensaba su autor | Un revisor con contexto limpio, con los criterios del encargo |

## 3. La pirámide de confianza

Lo que cuenta una ingeniera del equipo de Grok Bot en SpaceXAI, según un
resumen de su charla *(autoinformado: dice haber integrado miles de PR por mes
con pocas reversiones; no se verificó)*. Se ordena de abajo hacia arriba y cada
nivel cubre lo que el de abajo no puede:

1. **Comprobaciones deterministas.** Diseño de API que no permite el error,
   restricciones de arquitectura, reglas de lint. Fallan siempre igual y cuestan
   cero atención.
2. **Verificación en ejecución.** Tests, pruebas en la app real, capturas, logs.
3. **Verificación formal**, solo donde un error cuesta muchísimo.
4. **Revisión humana**, reservada para lo que ninguna comprobación decide.

La consecuencia práctica: **invierte primero en la base**. Automatizar un código
con malas bases solo multiplica la basura y gasta cómputo.

Una variante útil de la base son las **barreras estructurales**: prohibir los
patrones que producen bugs en tu proyecto y diseñar para que el camino más corto
sea también el correcto.

## 4. Cinco prácticas que funcionan

### 4.1 Define «terminado» antes de empezar

Cada encargo a un agente debe decir **cómo se sabrá que está bien**. Plantilla:

```
Objetivo:        <una frase>
Rutas:           <archivos o carpetas que puede tocar>
Restricciones:   <lo que no debe hacer>
Criterios:       <lo observable que debe cumplirse>
Verificación:    <comandos exactos: lint, tipos, tests, build>
Entrega:         <qué debe devolver: resumen, archivos tocados, salida de los comandos>
Prohibido:       <tocar tests existentes, desactivar lint, hacer push…>
```

Pásala **por ruta de archivo** cuando sea larga, no parafraseada de agente en
agente: cada reescritura la degrada *(verificado, Gentle AI)*.

### 4.2 Pide evidencia, no declaraciones

«Listo» no vale. Vale la salida real de los comandos de verificación. Mejor aún
si la compuerta los ejecuta ella misma y no confía en lo que el agente cuenta.

### 4.3 Revisa con otro: contexto limpio, sin escritura

Un revisor sirve de verdad si cumple las cuatro: **no participó** en el trabajo,
**puede ejecutar** algo que falle, **tiene el encargo** y **no puede arreglar** lo
que revisa. Si falla una, es teatro: un modelo revisándose a sí mismo tiene sesgo
a favor de su trabajo *(verificado)*. Que revise **otro proveedor o modelo** es
una ventaja cuando se puede, pero no hay medición pública de cuánto mejora.
Pídele que cite archivo y línea, que clasifique lo que encuentre y que cierre con
un veredicto (aprobado o cambios pedidos).

### 4.4 Un escritor por área; paralelismo con aislamiento

Muchos agentes sobre la misma carpeta se pisan. Lo que hacen todas las
herramientas que revisamos *(verificado en T3 Code, Conductor, Claude Code,
Cursor y Codex)* es dar **a cada agente su propio worktree y su propia rama**, y
fusionar después. Detalles en la sección 5.

### 4.5 Revisa artefactos, no solo código

Capturas, videos cortos, logs y diagramas se leen más rápido que un diff, y
muestran lo que de verdad hace el cambio. Pídeselos al agente cuando el cambio es
visible.

## 5. Agentes en paralelo sin chocar

Con git worktrees:

- Cada subagente que **implementa** recibe una carpeta propia y una rama propia
  (`atic/<padre>/<hijo>-<tema>`), creadas desde el estado actual del agente
  padre. Lo que el padre tenga sin commitear **no se hereda**.
- Los que solo **leen o revisan** pueden compartir tu carpeta, sin escribir.
- Cada hijo **hace commit al terminar** y nunca hace `push`.
- Declarar qué rutas le tocan a cada uno (`owns`) avisa de solapes antes de que
  se conviertan en conflictos.
- Al terminar todos, se **fusionan en una rama de integración** aparte, para
  probar el conjunto sin tocar tu checkout. Por defecto la fusión es manual: la
  decides tú.
- Si dos ramas chocan, se **aborta solo esa fusión**, se reportan los archivos y
  un agente resuelve el conflicto con el contexto de ambos lados. Nada se
  resuelve en silencio.
- **Cuidado con el disco y la memoria:** una carpeta de compilación por agente
  puede ocupar decenas de GB. Comparte una sola para pruebas pequeñas y compila
  el proyecto completo **una vez**, desde la integración, no desde cada hijo.
- Más agentes no es mejor: con 6 a 10 a la vez suele bastar, salvo máquina grande.

## 6. Reglas duras en el sistema, guías suaves en el prompt

Una instrucción en el prompt la puede ignorar el modelo; una regla del sistema,
no *(verificado, Anthropic)*:

- **Hooks de parada:** al terminar el turno, corren tus comprobaciones y, si
  fallan, devuelven al agente al trabajo con el motivo. Claude Code, Codex,
  Cursor y Gemini CLI los tienen, con formatos parecidos; OpenCode no documenta
  una parada con continuación *(verificado)*. Ponles un tope de reintentos.
- **Permisos y sandbox:** lo que no debe pasar, que no se pueda.
- **Reglas de tu repo hechas comprobación:** si tu `AGENTS.md` dice «toda vista
  usa tal ayudante», que una prueba lo exija. Una regla escrita que nadie hace
  cumplir termina ignorada.

## 7. Evals de las instrucciones del agente

Si corriges siempre el mismo error a mano, el problema está en las instrucciones.
Una práctica *(autoinformada, en el video)*: un **agente evaluador** prueba las
skills o reglas con casos de ejemplo, puntúa si el agente las siguió y ajusta el
texto. Empieza con 3 a 5 casos por skill que importe; no hace falta una
plataforma.

## 8. Qué no conviene copiar

- Una «constitución» o ceremonia obligatoria para cada cambio: frena más de lo que
  protege (lo admiten Spec Kit, OpenSpec y Kiro).
- Revisión automática con IA en cada push sin criterio: mucho ruido.
- «Ejecutar todas las tareas» sin una revisión entre medio.
- Medir el éxito con una sola cifra o con un solo ejemplo.
- Roles con personalidad como si fueran controles de calidad.

## 9. Medir que funciona

Cuatro números por entrega, guardados localmente, bastan para saber si tu flujo
mejora: **qué porcentaje pasó al primer intento**, **cuántas reversiones**,
**tiempo hasta fusionar** y **costo en cuota**. No existe una cifra pública fiable
de «entregas rechazadas» en producción *(verificado: no la encontramos)*; la tuya
es la que vale.

## 10. Empezar hoy, en un proyecto cualquiera

1. **Escribe los comandos de verificación** de tu proyecto en un solo lugar
   (lint, tipos, tests, build) y úsalos en todo encargo.
2. **Adopta la plantilla de encargo** de la sección 4.1.
3. **Pide un revisor ciego** al terminar las tareas que importan.
4. **Congela los tests** antes de que el agente implemente.
5. **Convierte tus tres reglas más violadas** en una prueba o un lint.
6. **Guarda una nota de decisiones** del proyecto en un archivo, no en la
   conversación (la memoria de un chat se pierde al compactar).

## 11. Qué ofrece hoy Atic Code y qué falta

| Pieza | Estado |
| --- | --- |
| Delegar a subagentes de otro proveedor o modelo, con roles (`implementation`, `research`, `review`, `design`, `test`) | **Existe** |
| Límites de profundidad y de hijos a la vez, cola, permisos subordinados al padre | **Existe** |
| Despertar al padre con el resultado del hijo | **Existe** |
| Módulo de git para worktrees, ramas e integración (crear, estado, fusionar con detección de conflictos, limpieza segura) | **Escrito y probado**; aún no en una versión publicada |
| Un worktree y una rama por subagente, commit automático al terminar, limpieza que no borra trabajo sin fusionar | **Escrito y probado**; falta publicar |
| Herramientas MCP `atic_worktrees`, `atic_integrate`, `atic_integration_status`, `atic_discard` y campos `isolation`, `owns`, `base`, `keep`, `integrate` en la delegación | **Contrato listo**; falta el lado del hub que fusiona |
| Fusión a una rama de integración, con agente que resuelve conflictos | **Planeado** |
| Estado de worktrees y de verificación en la tarjeta del subagente | **Planeado** |
| Plantilla de encargo y revisor ciego (solo texto en las guías) | **Planeado, sin código** |
| Archivo de comprobaciones por proyecto y compuerta al terminar | **Planeado** |
| Que el agente abra la app, la use y tome capturas (para cualquier proyecto: escritorio, web, terminal, móvil; el comando de arranque lo declara cada repo) | **Planeado** (casi todo ya existe como piezas sueltas, hechas a mano para nuestro caso) |
| Revisor de otro proveedor, evals de skills, medición local | **Planeado**, después |

El plan detallado, con tamaños y orden, está en `PLAN_CALIDAD_ATIC_CODE.md` y
`PLAN_WORKTREES_SUBAGENTES.md`. Las fuentes, con sus enlaces, en
`docs/investigacion/CALIDAD_*.md`.

## 12. Fuentes y su calidad

- **Verificadas leyendo la fuente:** documentación de Claude Code, Codex, Cursor
  y Gemini CLI sobre hooks; repositorios de Gentle AI, Spec Kit, OpenSpec, Kiro,
  BMAD, Task Master y Superpowers; entradas de Anthropic, OpenAI y Cognition;
  estudios y análisis de METR y Chroma.
- **Autoinformadas:** las cifras de la charla de SpaceXAI (resumen provisto por
  una persona, no el video) y las de Cognition sobre sus propios revisores.
- **No verificadas:** que un revisor de otro proveedor sea mejor que uno del
  mismo; el comportamiento real de Grok y OpenCode con paradas; y cualquier
  medición en Atic Code mismo, que todavía no existe.

Si algo de esta guía se contradice con lo que ves en tu proyecto, manda lo que
ves: las fuentes son un punto de partida, no una receta.
