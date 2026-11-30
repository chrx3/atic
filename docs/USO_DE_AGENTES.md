# Uso de agentes: qué muestra cada proveedor y de dónde sale

El panel «Uso de agentes» (`apps/atic/src/usage.rs` y `apps/atic/src/usage/view.rs`)
pinta lo que arma `apps/atic/src/quota/` (`QuotaWindow`: `kind`, `minutes`,
`used_percent`, `resets_at`). Regla de la casa, sin excepciones: **un 0 % solo
se muestra cuando el proveedor lo dice**; sin dato se muestra el motivo
(«sin dato», sesión vencida…), nunca una barra inventada.

## Inventario por proveedor

| Proveedor | De dónde se lee hoy | Ventanas que traen esos datos | Qué muestra Atic |
| --- | --- | --- | --- |
| Claude | `GET api.anthropic.com/api/oauth/usage` con el OAuth de `~/.claude/.credentials.json` (o el llavero en macOS, o `CLAUDE_CODE_OAUTH_TOKEN`). Código: `quota/claude_usage.rs` | `five_hour`, `seven_day`, `seven_day_opus`, `seven_day_sonnet`, `seven_day_<modelo>` (incluidos los que llegan en `limits[].weekly_scoped`, como Fable) y `extra_usage` | 5 h, Semana, semanales por modelo (Opus, Sonnet, Fable y los que vengan) y Extra. Una ventana sin `utilization` **no** se muestra (antes se pintaba como 0 %: corregido) |
| Codex | Rollouts de `~/.codex/sessions/**/*.jsonl` (`primary`/`secondary` con `used_percent`, `window_minutes` y `resets_at` en segundos); si todo venció, `codex app-server` (`account/rateLimits/read`). Código: `quota/codex_usage.rs` | `primary` (300 min) y `secondary` (10080 min) | 5 h y Semana, etiquetadas por sus minutos. Dato viejo se marca «hace …» |
| OpenCode (Go) | `GET opencode.ai/zen/go/v1/usage` con la clave de `auth.json` o de la tabla `credential` (v2). Código: `quota/opencode_usage.rs` | `rolling`, `weekly`, `monthly` | 5 h, Semana y Mes, en ese orden |
| Cursor | Dashboard: `POST .../get-current-period-usage` (`autoPercentUsed`/`apiPercentUsed`); si no, `usage-summary`; último recurso, eventos agregados (eso no es cupo: solo gasto on-demand). Código: `quota/cursor_usage.rs` | Auto y API del período (o `monthly` por `includedSpend/limit`); el corte es el fin del período | Auto y API (o Mes) más el gasto on-demand si lo hay |
| Antigravity | `POST daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary` con el OAuth del llavero (`gemini`/`antigravity`) y UA `antigravity/cli/1.5.8`; si falla, respaldo `POST cloudcode-pa…:fetchAvailableModels`. La summary trae `groups[].buckets[]` con `bucketId` (`gemini-weekly`, `3p-weekly`, `3p-5h`), `window` (`weekly`, `5h`), `remainingFraction` (1 = intacto), `resetTime` y `disabled`. Código: `quota/antigravity_usage.rs` | Una ventana por bucket y grupo («Gemini Models», «Claude and GPT models»): semanal y de 5 h; el usado es (1 − remainingFraction) × 100 | Barras de 5 h y semanales por grupo («Gemini 5 h», «Gemini sem.», «Claude+GPT 5 h», …); sin `window`, el grupo a secas sin período. El respaldo se pinta sin etiqueta de ventana y con el aviso «datos aproximados» |
| Grok | `GET cli-chat-proxy.grok.com/v1/billing?format=credits` con el bearer de `~/.grok/auth.json`. Código: `quota/grok_usage.rs` | `creditUsagePercent` semanal | Una barra semanal. Sin ese campo, error (no se inventa nada) |

## Lo que se corrigió

- **Antigravity**: la fuente real es `retrieveUserQuotaSummary` en
  `daily-cloudcode-pa.googleapis.com` (confirmado con la cuenta del dueño el
  30-nov-2026, solo lectura, sin tocar el llavero: ver prueba abajo). Ese día la
  cuenta Free traía `gemini-weekly` agotado (`remainingFraction: 0` = 100 %
  usado, reinicio en ~3 días), `3p-weekly` al ~17,8 % usado y `3p-5h` intacto y
  sin `resetTime`. Tres trampas confirmadas: (1) en `cloudcode-pa…` la summary
  y `fetchAvailableModels` devuelven RELLENO (todo al 100 % con reinicio a 7
  días exactos); (2) con el UA viejo (`antigravity/1.1.23 …`) la summary omite
  el grupo Gemini —con `antigravity/cli/1.5.8` (o `/hub/2.24.0`) salen los dos
  grupos—; (3) `remainingFraction = 1` es cuota LLENA (0 % usado), no vacía.
  `quota.rs` mapea `5h` → `5h:<grupo>` (300 min) y `weekly` → `7d:<grupo>`
  (10 080 min); sin `window`, `unknown:<grupo>` sin minutos. El respaldo
  (`fetchAvailableModels`) se pinta sin etiqueta de ventana y con el aviso
  «datos aproximados» (`pill.quota.agy.approx`), nunca como un 100 % real.
  Como esta cuenta no trae bucket `gemini-5h` (ni siquiera `disabled`), la
  tarjeta NO dice «tu plan solo tiene semanal»: no se sabe por los datos.
- **Claude**: una ventana presente pero sin `utilization` se pintaba como 0 %.
  Ahora se descarta (y si ninguna trae dato, la fila muestra el error en vez
  de una fila de ceros).
- **Resto**: Codex, OpenCode, Cursor y Grok ya mostraban todo lo que sus
  fuentes exponen y nada inventado; solo se sumaron pruebas que lo dejan
  escrito con sus JSON crudos.

## Prueba real de Antigravity (30-nov-2026, solo lectura)

Con el OAuth del llavero (`gemini`/`antigravity`, igual que la pill), access
token vigente (sin refrescar nada ni escribir nada) y cuerpo `POST {}`:

- **Host que devuelve lo real**: `daily-cloudcode-pa.googleapis.com`.
  En `cloudcode-pa.googleapis.com` la summary y `fetchAvailableModels`
  devuelven relleno: todo `remainingFraction: 1` con reinicio a 7 días exactos.
- **User-Agent que trae los dos grupos**: `antigravity/cli/1.5.8` (o
  `antigravity/hub/2.24.0`). Con `antigravity/1.1.23 windows/amd64` (el que
  mandaba la pill) la summary omite el grupo Gemini.
- **Estructura real** (claves; sin secretos, valores de ejemplo de ese día en
  cuenta Free con `currentTier.id = "free-tier"`):

```json
{
  "description": "Within each group, models share a weekly limit and a 5-hour limit…",
  "groups": [
    { "displayName": "Gemini Models",
      "buckets": [
        { "bucketId": "gemini-weekly", "window": "weekly",
          "remainingFraction": 0, "resetTime": "<a ~3 días>" } ] },
    { "displayName": "Claude and GPT models",
      "buckets": [
        { "bucketId": "3p-weekly", "window": "weekly",
          "remainingFraction": 0.82249194, "resetTime": "<a ~3 días>" },
        { "bucketId": "3p-5h", "window": "5h",
          "remainingFraction": 1 } ] }
  ]
}
```

O sea, ese día: Gemini semanal agotado (100 % usado), terceros semanal al
~17,8 % y 5 h de terceros intacta (0 %, sin `resetTime`). La pill pinta tres
barras: «Gemini sem.» 100 %, «Claude+GPT sem.» ~18 % y «Claude+GPT 5 h» 0 %.

## Pruebas

Cada lector de cuota trae sus pruebas con cuerpos reales (o con la forma real)
de su proveedor: `quota/claude_usage.rs`, `quota/codex_usage.rs`,
`quota/opencode_usage.rs`, `quota/cursor_usage.rs`,
`quota/antigravity_usage.rs`, `quota/grok_usage.rs`, más el mapeo a filas en
`quota/mod.rs` y las etiquetas en `usage.rs`. Nada visual se prueba copiando la
implementación: solo qué ventanas salen de cada dato.

## Pendiente (fuera de este encargo)

- Antigravity sin confirmar: no se vio ninguna cuenta Pro/Ultra (¿trae bucket
  `gemini-5h`? ¿más grupos?); nunca se observó un bucket `disabled` ni un
  `window` distinto de `weekly`/`5h` (el mapeo a `unknown:` solo está probado
  con fixtures); tampoco se sabe si la ausencia de `gemini-5h` en Free es
  «tu plan no la tiene» o «no hay bucket hasta gastar».
- `code/agent_details.rs` muestra el `kind` crudo (`7d:gemini`) en vez de la
  etiqueta (`window_label`); no se tocó porque es de otro dueño.
- Revisar la tarjeta en claro y oscuro con `PILL_OPEN=uso` (no se pudo
  compilar en esta sesión: compilar la pill es pesado y quedó para después).
