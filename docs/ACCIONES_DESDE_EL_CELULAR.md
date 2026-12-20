# Acciones del PC desde el celular (contrato F3a)

Este documento define el contrato entre la pill de escritorio (`atic`) y Atic Android (`atic-android`) para listar y ejecutar las acciones del registro del PC desde el celular, sobre el canal `atic-sync`.

## 1. Función y compatibilidad

- **Constante de protocolo:** `feature::ACTIONS = "actions"` (`crates/sync/src/proto.rs`).
- **FFI Kotlin:** `feature_actions()` devuelve `"actions"`.
- **Anuncio:**
  - El **celular** la incluye siempre en `feature::all()` (sabe leer `ToPhone::Actions` y `ToPhone::ActionResult`).
  - El **PC** la anuncia en `Welcome.features` (y en `ToPhone::Features` si cambia en vivo) solo si el interruptor **Ajustes → Celular → Ejecutar acciones del PC** está prendido.
- **Compatibilidad hacia atrás:**
  - Un PC viejo no anuncia `"actions"`: `list_actions` y `run_action` devuelven `false` en el celular y no mandan nada por la red.
  - Un celular viejo no anuncia `"actions"`: el PC ignora `ListActions` / `RunAction` y nunca envía `Actions` / `ActionResult`.
- **Valor por defecto en el PC:** **prendido** (`actions: true` en `phone.json`, coherente con la decisión D3: el celular emparejado es de confianza). Si el usuario lo apaga, el PC deja de anunciar `"actions"` al tiro (`ToPhone::Features`) y rechaza pedidos en vuelo.

> **Nota sobre permisos:** mientras «Ejecutar acciones del PC» esté prendido, el celular puede ejecutar cualquier acción publicada en el registro (salvo el dominio `phone.*`), independientemente del interruptor «Controlar el PC». Las acciones que mueven mouse o teclado, pegan con atajos sintéticos, bloquean/suspenden el equipo o cierran procesos **no se publican** en el registro para el celular.

## 2. Mensajes del protocolo (JSON)

Todos usan `serde(tag = "type", rename_all = "camelCase")`.

### Celular → PC (`ToDesktop`)

#### `listActions`
Pide el catálogo de acciones del PC (excluyendo el dominio `phone.*`, que no tiene sentido ejecutar desde el propio celular).

```json
{
  "type": "listActions",
  "reqId": "uuid-o-contador-unico"
}
```

#### `runAction`
Ejecuta una acción por su `id`. `input` es un **objeto JSON serializado como texto** (cadena vacía `""` o `"{}"` si la acción no pide entrada).

```json
{
  "type": "runAction",
  "reqId": "uuid-o-contador-unico",
  "id": "tasks.add",
  "input": "{\"text\":\"Revisar PR\"}"
}
```

### PC → Celular (`ToPhone`)

#### `actions`
Respuesta a `listActions` con el mismo `reqId`.

```json
{
  "type": "actions",
  "reqId": "uuid-o-contador-unico",
  "actions": [
    {
      "id": "tasks.add",
      "title": "Agregar tarea",
      "description": "Crea una tarea nueva en la lista de hoy.",
      "risk": "act",
      "available": true,
      "input": "{\"properties\":{\"text\":{\"description\":\"Texto de la tarea\",\"type\":\"string\"}},\"required\":[\"text\"],\"type\":\"object\"}"
    },
    {
      "id": "system.servers",
      "title": "Listar servidores",
      "description": "Lista servidores locales en ejecución.",
      "risk": "read",
      "available": false,
      "reason": "Solo disponible en Windows",
      "input": "{\"properties\":{},\"type\":\"object\"}"
    }
  ]
}
```

Campos de `ActionInfo`:

| Campo | Tipo | Descripción |
| --- | --- | --- |
| `id` | `string` | Identificador `dominio.verbo` (p. ej. `tasks.add`, `media.control`). Nunca empieza con `phone.`. |
| `title` | `string` | Nombre corto en español para mostrar en la lista y encabezados. |
| `description` | `string` | Qué hace y cuándo usarla (útil como subtítulo o detalle). |
| `risk` | `string` | `"read"`, `"act"`, `"send_out"` o `"sensitive"`. |
| `available` | `bool` | Si se puede ejecutar ahora mismo. |
| `reason` | `string?` | Por qué no está disponible (presente si `available == false`). |
| `input` | `string` | JSON Schema del objeto de entrada, serializado como texto. |

#### `actionResult`
Respuesta a `runAction` con el mismo `reqId`.

Éxito:

```json
{
  "type": "actionResult",
  "reqId": "uuid-o-contador-unico",
  "ok": true,
  "result": "{\"id\":7,\"text\":\"Revisar PR\",\"pending\":3}"
}
```

> **Importante:** `result` ya viene **desenvuelto**: es directamente el valor que devolvió la acción (sin el sobre `{ "id", "ok", "result" }` de la API HTTP del hub).

Error:

```json
{
  "type": "actionResult",
  "reqId": "uuid-o-contador-unico",
  "ok": false,
  "code": "bad_request",
  "message": "tasks.add: falta «text»"
}
```

Códigos de error posibles (`code`):

| Código | Significado |
| --- | --- |
| `bad_request` | `id` inválido (o `phone.*`), JSON mal formado, entrada que no es objeto o falla el esquema (`required`, `type`, `enum`). |
| `not_found` | No existe ninguna acción con ese `id` en el PC. |
| `unavailable` | La acción no está disponible en este momento (`message` trae el motivo). |
| `denied` | La acción fue denegada (p. ej. por una política del PC). |
| `failed` | La acción falló o entró en pánico al ejecutarse (`message` trae el detalle). |
| `too_large` | El resultado superó `MAX_ACTION_RESULT_BYTES` (1 MiB) y no se envió. |

### Topes

| Constante | Valor | Qué acota |
| --- | --- | --- |
| `MAX_ACTIONS` | `500` | Acciones máximas en un `ToPhone::Actions`. |
| `MAX_ACTION_REQ_ID` | `128` bytes | Largo de `req_id` (no vacío). |
| `MAX_ACTION_ID` | `128` bytes | Largo de `id` (no vacío). |
| `MAX_ACTION_INPUT_BYTES` | `256 KiB` | Largo de `input` en bytes. |
| `MAX_ACTION_RESULT_BYTES` | `1 MiB` | Largo de `result` en bytes (si se pasa, vuelve `ok: false, code: "too_large"`). |

## 3. API FFI para Android (`atic-sync-ffi`)

### Constante / función suelta

```kotlin
fun featureActions(): String // "actions"
```

### Record `ActionInfo`

```kotlin
data class ActionInfo(
    val id: String,
    val title: String,
    val description: String,
    val risk: String,
    val available: Boolean,
    val reason: String? = null,
    val input: String,
)
```

### Métodos en `AticPhone`

```kotlin
/**
 * Pide la lista de acciones del PC. La respuesta llega a PhoneListener.onActions
 * con el mismo reqId. Devuelve false si el PC no anuncia "actions" o reqId no vale.
 */
fun listActions(desktopId: String, reqId: String): Boolean

/**
 * Ejecuta una acción del PC. input es un objeto JSON como texto ("" o "{}" si no lleva
 * parámetros). La respuesta llega a PhoneListener.onActionResult con el mismo reqId.
 * Devuelve false si el PC no anuncia "actions" o algún campo supera los topes.
 */
fun runAction(desktopId: String, reqId: String, id: String, input: String): Boolean
```

### Callbacks en `PhoneListener`

```kotlin
fun onActions(desktopId: String, reqId: String, actions: List<ActionInfo>)

fun onActionResult(
    desktopId: String,
    reqId: String,
    ok: Boolean,
    result: String?,
    code: String?,
    message: String?,
)
```

> Los callbacks llegan desde un hilo de tokio: pasa el resultado al hilo principal (o a un `StateFlow`/`Channel` en Kotlin).

## 4. Flujo recomendado en Atic Android

1. Al conectarse un PC (en `onLink` → `LinkState.Connected`), verifica `features.contains(featureActions())`.
   - Si no la tiene, oculta o deshabilita la pantalla «Acciones» para ese PC (o muestra «Actualiza Atic en tu PC»).
   - Si el usuario apaga el interruptor en el PC, llega un nuevo `LinkState.Connected` sin `"actions"`: deshabilita la vista y cancela pedidos pendientes.
2. Para abrir la pantalla «Acciones», genera un `reqId` único (p. ej. `UUID.randomUUID().toString()`) y llama `listActions(desktopId, reqId)`.
   - Guarda `reqId` en un mapa de pendientes; al llegar `onActions(desktopId, reqId, actions)`, agrupa por dominio (`id.substringBefore('.')`) y muestra cada acción con su `title`, `description`, badge de `risk` y estado `available` (`reason` si está deshabilitada).
   - No muestres las acciones `phone.*` (el PC ya las filtra).
3. Cuando el usuario toca una acción disponible:
   - Si `input` tiene `properties` no vacías, abre un formulario armado desde el JSON Schema (sección 6). Si no tiene `properties`, pasa directo al paso siguiente.
   - Si `risk == "sensitive"`, pide confirmación en el celular (sección 5).
   - Genera un `reqId`, regístralo como pendiente y llama `runAction(desktopId, reqId, action.id, inputJson)`.
   - Usa un timeout del lado del celular de **45 s** (las acciones del PC deben terminar en menos de ~40 s).
   - Al llegar `onActionResult(desktopId, reqId, ok, result, code, message)`:
     - Si `ok == true`, muestra confirmación y el `result` formateado (si no es `{}` ni `null`).
     - Si `ok == false`, muestra `message` (o un texto genérico según `code`).

## 5. Confirmación de acciones `sensitive` en el celular

Decisión de diseño: el celular emparejado es de confianza (**D3**) y es el usuario quien tiene el celular en la mano. Por eso:

- En el PC, `Registry::run_known` **NO muestra aviso** cuando `who` es `Requester::Phone(_)`. El usuario no tendría sentido que tenga que levantarse al PC para confirmar algo que tocó en su celular.
- **Atic Android DEBE pedir confirmación local** antes de llamar `runAction` para cualquier acción con `action.risk == "sensitive"`.
- El diálogo de confirmación debería mostrar:
  - Título claro con `action.title` (p. ej. «¿Ejecutar «Tomar captura»?»)
  - `action.description`
  - Un resumen legible de los parámetros que se enviarán (si los hay)
  - Botones «Cancelar» (por defecto / no destructivo) y «Ejecutar».
- Acciones `read`, `act` y `send_out` pueden ejecutarse directo sin confirmación previa.
- Conviene resaltar visualmente las acciones `sensitive` en la lista (p. ej. un ícono o etiqueta «Sensible»).

## 6. Cómo armar el formulario desde el JSON Schema

Cada acción entrega `input` como un JSON Schema de objeto:

```json
{
  "type": "object",
  "properties": {
    "text": { "type": "string", "description": "Texto de la tarea" },
    "limit": { "type": "integer", "description": "Cuántos ítems traer" },
    "muted": { "type": "boolean", "description": "Silenciar o activar" },
    "mode": { "type": "string", "enum": ["focus", "short", "long"], "description": "Modo" }
  },
  "required": ["text"]
}
```

Mapeo recomendado en Jetpack Compose:

| Esquema de la propiedad | Control sugerido | Valor en el JSON |
| --- | --- | --- |
| Tiene `enum` (arreglo) | `ExposedDropdownMenuBox` o chips de selección única | El elemento elegido del arreglo (conservando su tipo JSON: string, int o bool). |
| `type == "string"` | `OutlinedTextField` (una línea o multilínea) | `String`. Si no es `required` y queda vacío, **omitir la clave** del objeto JSON. |
| `type == "integer"` | `OutlinedTextField` con `KeyboardType.Number` (validar entero) | Número JSON entero (`Long`). Si no es `required` y queda vacío, omitir. |
| `type == "number"` | `OutlinedTextField` con `KeyboardType.Decimal` (validar float) | Número JSON decimal (`Double`). Si no es `required` y queda vacío, omitir. |
| `type == "boolean"` | `Switch` | `true` o `false` (`Boolean`). |
| `type == "array"` / `"object"` / desconocido | Campo de texto JSON (validado antes de enviar) | Parseado como `JsonElement` (si no es `required` y queda vacío, omitir). |

Reglas de validación antes de enviar `runAction`:

1. Revisar que cada nombre en `required` tenga valor no vacío (en `string`, no vacío; en `integer`/`number`, número válido; en `boolean`, siempre tiene valor).
2. Respetar `minimum` / `maximum` si vienen en propiedades numéricas (opcional, el PC igual valida).
3. Serializar solo las propiedades con valor en un `JsonObject` y pasarlo como `input` (`"{}"` si no hay ninguna).
4. En el registro del PC, `validate_input` revisa `type == "object"`, `required`, `type` y `enum`; si algo no calza devuelve `bad_request` con un mensaje claro en español.
