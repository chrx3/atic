# Antigravity: qué devuelve de verdad la API de cuotas (nube) y dónde (no) está la ventana de 5 h

Investigación de solo lectura (30-nov-2026, ~14:22–14:26 UTC, `agy` 1.5.20 en esta máquina).
Garantías cumplidas: solo se leyó el access token del llavero (`gemini`/`antigravity`,
igual que `apps/atic/src/quota/antigravity_usage.rs` + `os_keychain.rs`); el token
estaba vigente (expiraba ~37 min después) así que **no se refrescó nada ni se
escribió el llavero**; solo POST de lectura a `cloudcode-pa.googleapis.com` con
scripts en `$TMPDIR` (fuera del repo); ningún secreto en este informe
(`<redactado>`), ningún temporal con secretos queda en el repo.

## 1. Resumen ejecutivo

- **Ningún endpoint de la nube trae una ventana de 5 horas.** Los tres endpoints
  de cuota responden solo ventanas semanales: todos los `resetTime` son
  **exactamente la hora de la petición + 7 días** (`2026-11-30T14:2x → 2026-12-07T14:2xZ`).
- **0 % significa cuota LLENA, no vacía.** `remainingFraction = 1.0` = queda el
  100 % (Atic calcula `used = (1 − remaining) × 100`). Hoy la cuenta está intacta:
  todo en `1.0`, de ahí las dos barras en 0 % con reinicio en 7 días. Es correcto.
- `fetchAvailableModels` (el que usa Atic) trae por modelo **solo**
  `quotaInfo { remainingFraction, resetTime }`. Nada de buckets, tiers, créditos,
  `rateLimit`, `quotaType` o ventanas cortas.
- `retrieveUserQuotaSummary` es el único con concepto de ventana (`window`), pero
  el único valor observado es `"weekly"`, y además **solo lista 1 grupo**
  («Claude and GPT models»); el grupo Gemini no aparece en el summary.
- Los «banked resets» (el mecanismo más parecido a un reinicio anticipado) existen
  en el cliente (`ClaimBankedQuotaReset`, TUI «Banked Resets / [y] Reset now»),
  pero su RPC es del language server local (gRPC), **404 por REST**: Atic no
  puede consultarlos por la nube.
- El informe hermano `ANTIGRAVITY_CUOTA_LOCAL.md` confirma por el lado local que
  no hay identificadores `FiveHour`/`5h` en el binario. Conclusión conjunta:
  **la ventana de 5 h no es observable hoy con ningún método de solo lectura**.

## 2. Respuestas reales (redactadas)

Hora de las llamadas: `2026-11-30T14:22–14:25Z`. Cuerpo mínimo aceptado en todos: `POST {}`
con `Authorization: Bearer <redactado>`, `User-Agent: antigravity/1.1.23 windows/amd64`.

### 2.1 `POST /v1internal:fetchAvailableModels` → 200 (el que usa Atic)

Claves raíz (13): `models`, `agentModelSorts`, `defaultAgentModelId`,
`tabModelIds`, `commandModelIds`, `commitMessageModelIds`, `mqueryModelIds`,
`webSearchModelIds`, `audioTranscriptionModelIds`, `imageGenerationModelIds`,
`tieredModelIds`, `experimentIds`, `sharedModelExperiments`.
Nada de cuota fuera de `models`.

16 modelos. Por modelo, claves de capacidad (ejemplo Gemini):
`displayName, supportsImages, supportsThinking, minThinkingBudget/thinkingBudget/thinkingLevel,
recommended, maxTokens, maxOutputTokens, model, apiProvider, modelProvider,
supportedMimeTypes, modelExperiments, [vertexModelId | tagTitle/tagDescription |
requiresImageOutputOutsideFunctionResponses | isInternal/promptTemplaterType/…]`,
más **`quotaInfo`**. `quotaInfo` tiene exactamente estas formas y ninguna otra
clave en ningún modelo:

- 12 modelos visibles: `{ "remainingFraction": 1, "resetTime": "2026-12-07T14:22:15Z" }`
  (los 12 con el **mismo** `resetTime` al segundo).
- 4 internos (`chat_20706`, `chat_23310`, `tab_flash_lite_preview`,
  `tab_jump_flash_lite_preview`): `{ "remainingFraction": 1 }` **sin** `resetTime`.

Ids (16): `chat_20706`, `chat_23310`, `claude-opus-4-6-thinking`,
`claude-sonnet-4-6`, `gemini-2.5-flash`, `gemini-2.5-flash-lite`,
`gemini-2.5-flash-thinking`, `gemini-2.5-pro`, `gemini-3-flash`,
`gemini-3.1-flash-image`, `gemini-3.1-flash-lite`, `gemini-3.5-flash-lite`,
`gemini-3.8-flash-tiered`, `gpt-oss-120b-medium`, `tab_flash_lite_preview`,
`tab_jump_flash_lite_preview`. Los `tagDescription` de Claude/GPT avisan que el
acceso de terceros al plan actual termina el 18-nov-2026 (planes Pro/Ultra).

### 2.2 `POST /v1internal:retrieveUserQuota` → 200

Raíz: solo `{ "buckets": […] }` (16 entradas, una por modelo). Claves por bucket:
`modelId, tokenType, remainingFraction` (+ `resetTime` solo en los 12 visibles;
los 4 internos/tab sin `resetTime`, igual que en 2.1). Ejemplo:

```json
{ "modelId": "gemini-3-flash", "tokenType": "WTUS",
  "remainingFraction": 1, "resetTime": "2026-12-07T14:25:08Z" }
```

`tokenType` vale `"WTUS"` en los 16 (constante, no es dato personal).
Mismos valores que `fetchAvailableModels` (misma fracción, `resetTime` = hora de
esta llamada + 7 d). No aporta ventana corta ni campo extra.

### 2.3 `POST /v1internal:retrieveUserQuotaSummary` → 200 (el único con `window`)

```json
{
  "description": "Within each group, models share a weekly limit. Quota is consumed
    proportionally to the cost of the tokens. Thus, limits will last longer with shorter
    tasks or using more cost-effective models. Your weekly limit is tied directly to
    your individual tier.",
  "groups": [
    {
      "displayName": "Claude and GPT models",
      "description": "Models within this group: Claude Opus, Claude Sonnet, GPT-OSS",
      "buckets": [
        { "bucketId": "3p-weekly", "displayName": "Weekly Limit Remaining",
          "window": "weekly", "resetTime": "2026-12-07T14:25:08Z",
          "remainingFraction": 1 }
      ]
    }
  ]
}
```

Observaciones: un solo `window` con valor `"weekly"`; **falta el grupo Gemini**
(aquí solo bucket `3p-weekly` = terceros). El summary parece listar solo
buckets de terceros, mientras `fetchAvailableModels` trae ambos grupos.

### 2.4 `POST /v1internal:loadCodeAssist` → 200 (tier, sin cuota numérica)

Claves raíz: `currentTier, allowedTiers, cloudaicompanionProject, gcpManaged,
paidTier, upgradeSubscriptionUri`. `currentTier.id = "free-tier"`,
`name = "Antigravity"`; `paidTier = { id: "g1-plus-tier", name: "Google AI Plus",
description: "Antigravity Starter Quota", upgradeSubscriptionUri:
"https://antigravity.google/g1-upgrade" }`
(«Google AI Plus users receive the minimum base limits… upgrade to Google AI Pro
or above to receive higher rate limits»). `upgradeSubscriptionUri` de la tier
actual contiene `Email=<redactado>&continue=…one.google.com/ai` y el texto
«Upgrade to get 1,500 model requests per day… with Google AI Pro».

### 2.5 Resto de hermanos (solo lectura)

| Endpoint | Método/cuerpo | Resultado |
|---|---|---|
| `v1internal:fetchUserInfo` | `POST {}` | 200 `{ regionCode: "CL", userSettings: {…} }` — sin cuota |
| `v1internal:getCodeAssistGlobalUserSetting` | `POST {}` | **404** (no expuesto en REST) |
| `v1internal:listModelConfigs` | `POST {}` | **400** `INVALID_ARGUMENT` (pide argumentos; es catálogo, no cuota) |
| `v1main:fetchQuotaStatus`, `v1internal:fetchQuotaStatus`, `v1internal:claimBankedQuotaReset` | `POST {}` | **404** en `cloudcode-pa` (son métodos gRPC del language server, no REST; ver informe local). `claimBankedQuotaReset` además sería mutación: no llamarlo |

## 3. Análisis de los `resetTime`

- Los 12 modelos visibles (Gemini + Claude + GPT) comparten el **mismo**
  `resetTime` = petición + 7 días exactos en los tres endpoints y en las tres
  llamadas (14:22, 14:24, 14:25). Es una ventana semanal rodante por cuenta,
  no por modelo.
- 0 % usado con reinicio en 7 días = `remainingFraction: 1` en todo: **cuota llena**.
  Si el dueño esperaba ver consumo, es porque esta cuenta no ha gastado nada en
  la ventana vigente (o se acaba de renovar).
- Los modelos internos/tab no traen `resetTime`: Atic hace bien en ignorarlos
  (igual que hoy).
- **No hay ningún `resetTime` a ~5 h ni campo de ventana corta en ninguna
  respuesta.** Hipótesis restantes, sin confirmar: (a) la ventana corta solo
  aparece cuando hay consumo parcial o en tiers de pago; (b) el límite de 5 h
  se aplica en el servidor al generar (`429`/`RESOURCE_EXHAUSTED` con reintento)
  sin exponerse en los endpoints de cuota; (c) vive solo en el `FetchQuotaStatus`
  gRPC interno (ver informe local: sin valores confirmados).

## 4. Recomendación concreta para Atic (sin romper lo actual)

1. **Mantener `fetchAvailableModels` como fuente única** (`antigravity_usage.rs`
   ya lo hace bien): es el único que trae ambos grupos (incluido Gemini, que el
   summary omite) y funciona solo con el CLI. No inventar una barra de 5 h.
2. **Aclarar el 0 % en la UI si hace falta**: con `remainingFraction = 1` la
   barra en 0 % es correcta (cuota llena). El malentendido probable del dueño es
   ese, no un dato faltante.
3. Opcional barato: usar `retrieveUserQuotaSummary` como lector secundario solo
   para los nombres oficiales de grupo (`displayName`/`description` con la lista
   de modelos) y para vigilar si algún día aparece un bucket con
   `window != "weekly"`; mapear `window` a minutos solo cuando se observe un
   valor real (≈300). Mientras tanto, no prometer 5 h.
4. No llamar jamás a `claimBankedQuotaReset` desde la pill (es mutación con
   confirmación `[y] Reset now` en el TUI) ni implementar descubrimiento del
   language server local (frágil y, según el informe hermano, sin dato extra).

## 5. Qué quedó sin confirmar

- Valores de `window` distintos de `"weekly"` y de `QuotaSummaryBucket` con
  `RemainingAmount` (hoy todo es `RemainingFraction`).
- Por qué el summary omite al grupo Gemini (¿solo buckets `3p-*`? ¿propio de
  `free-tier`?).
- Si con consumo parcial o en tier de pago aparece alguna ventana corta o
  buckets extra. Requiere repetir estas mismas llamadas con la cuenta gastada.
- Contenido de `FetchQuotaStatus` gRPC (solo accesible con IDE abierto).
